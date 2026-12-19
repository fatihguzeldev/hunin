//! spelling searches only propose exact keys. check membership using the
//! same scoped selection and source authority as an exact request.
use super::page::{Key, Page, partial};
use super::*;
use rusqlite::OptionalExtension;

fn tokens(s: &str) -> BTreeSet<&str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect()
}

pub(super) fn validate(q: &Value) -> Result<()> {
    let text = q["selector"]["key"].as_str().ok_or_else(invalid)?;
    if q["selector"]["kind"] == "artifact"
        || if q["match"] == "fuzzy" {
            text.chars().count() < 3
        } else {
            tokens(text).is_empty()
        }
    {
        return Err(invalid());
    }
    Ok(())
}

// optimal string alignment needs only the preceding two rows.
fn distance(a: &[char], b: &[char]) -> Option<usize> {
    let bound = if a.len() > 7 { 2 } else { 1 };
    if a.len().abs_diff(b.len()) > bound {
        return None;
    }
    let mut prev: Vec<_> = (0..=b.len()).collect();
    let mut older = prev.clone();
    for (i, x) in a.iter().enumerate() {
        let mut row = vec![i + 1];
        for (j, y) in b.iter().enumerate() {
            let mut cost = (prev[j] + usize::from(x != y)).min(1 + row[j].min(prev[j + 1]));
            if i > 0 && j > 0 && x == &b[j - 1] && y == &a[i - 1] {
                cost = cost.min(older[j - 1] + 1);
            }
            row.push(cost);
        }
        if row.iter().all(|&n| n > bound) {
            return None;
        }
        older = prev;
        prev = row;
    }
    (prev[b.len()] <= bound).then_some(prev[b.len()])
}

impl Frame<'_> {
    pub(super) fn suggest(&self, q: &Value, p: &mut Page, reply: &mut Value) -> Result<()> {
        let kind = q["selector"]["kind"].as_str().ok_or_else(invalid)?;
        let query = q["selector"]["key"].as_str().ok_or_else(invalid)?;
        let folded = query.to_ascii_lowercase();
        let letters: Vec<_> = folded.chars().collect();
        let words = tokens(&folded);
        let mut seek=self.db.prepare_cached("SELECT key FROM search_postings WHERE generation=?1 AND tag=?2 AND key>?3 AND revision<=?4 ORDER BY key LIMIT 1")?;
        let mut result = vec![];
        let mut room: usize = if self.summary { 4096 } else { 61000 };
        room = room.saturating_sub(size(reply) + 400);
        let mut progressed = false;
        let mut exhausted = false;
        // finish packing examined keys before returning a budget interruption.
        // the key still being checked must be retried on the next page.
        let scan = (|| -> Result<()> {
            for _ in 0..if self.summary { 64 } else { 256 } {
                let last = p.after.as_ref().map_or("", |k| k.5.as_str());
                let key: Option<String> = seek
                    .query_row(params![p.generation, kind, last, p.cutoff], |r| r.get(0))
                    .optional()?;
                let Some(key) = key else {
                    exhausted = true;
                    break;
                };
                self.charge(key.len())?;
                let selector = json!({"kind":kind,"key":key});
                self.permit(&selector)?;
                let candidate = key.to_ascii_lowercase();
                let score = if q["match"] == "fuzzy" {
                    distance(&letters, &candidate.chars().collect::<Vec<_>>())
                } else {
                    let terms = tokens(&candidate);
                    words.is_subset(&terms).then(|| terms.len() - words.len())
                };
                if let Some(score) = score {
                    let mut exact = q.clone();
                    exact["selector"] = selector.clone();
                    exact["match"] = json!("exact");
                    let mut start = p.clone();
                    start.after = None;
                    if let Some(hit) = self.candidates(&exact, &start, "", 1)?.first()
                        && self.inspect(hit, &exact, &start)?.is_some()
                    {
                        let obj = exact.as_object_mut().unwrap();
                        obj.remove("mode");
                        obj.remove("continuation");
                        obj.remove("view");
                        let mut filters = json!({});
                        for field in ["run", "source", "schema", "investigation"] {
                            if let Some(v) = obj.remove(field) {
                                filters[field] = v;
                            }
                        }
                        if !filters.as_object().unwrap().is_empty() {
                            exact["filters"] = filters;
                        }
                        let reason = if query == key {
                            "exact"
                        } else if folded == candidate {
                            "ascii_case"
                        } else {
                            q["match"].as_str().unwrap()
                        };
                        let suggestion = json!({"selector":selector,"reason":reason,"score":score,"next":{"name":"hunin_find","arguments":exact}});
                        if !self.summary {
                            if result.len() == 64 || size(&suggestion) + 1 > room {
                                reply["more"] = json!("yes");
                                break;
                            }
                            room -= size(&suggestion) + 1;
                        }
                        result.push((
                            (query != key, folded != candidate, score, key.clone()),
                            suggestion,
                        ));
                    }
                }
                progressed = true;
                p.after = Some(Key(
                    0,
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    key,
                ));
            }
            Ok(())
        })();
        if scan.is_ok() && !exhausted && reply["more"] == "no" {
            partial(reply, "candidates");
            reply["more"] = json!("unknown");
        }
        if self.summary {
            result.sort_by(|a, b| a.0.cmp(&b.0));
        } else if !exhausted && progressed {
            reply["continuation"] = json!(self.encode(q, p)?);
        }
        for (_, item) in result {
            if self.summary {
                if reply["items"].as_array().unwrap().len() == 3 || size(&item) + 1 > room {
                    reply["more"] = json!("yes");
                    break;
                }
                room -= size(&item) + 1;
            }
            reply["items"].as_array_mut().unwrap().push(item);
        }
        scan
    }
}
