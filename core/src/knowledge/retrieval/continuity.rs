//! a refresh walks publication transitions rather than diffing two summaries.
use super::page::{Key, Page, pack, partial, summary};
use super::*;

const SECTIONS: [&str; 5] = [
    "effects",
    "disputes",
    "disposition",
    "questions",
    "evidence",
];
const MEMBERS: &str = include_str!("continuity/members.sql");

impl Reader<'_> {
    /// opens a durable inquiry or one independently pageable section.
    pub fn resume(&self, request: &Value) -> Result<Value> {
        let mut q = request.clone();
        if q["kind"] == "investigation" {
            let fields = q.as_object_mut().ok_or_else(invalid)?;
            fields.remove("kind");
            let id = fields.remove("id").ok_or_else(invalid)?;
            fields.insert("investigation".into(), id);
        }
        let short = summary(&q, &["investigation", "section", "target", "use"])?;
        let section = q
            .get("section")
            .map(|s| {
                s.as_str()
                    .filter(|s| SECTIONS.contains(s))
                    .ok_or_else(invalid)
            })
            .transpose()?;
        if !short && section.is_none() {
            return Err(invalid());
        }
        self.read(short, |frame| frame.resume(&q, section))
    }

    /// `since` is exclusive. the destination view is pinned on the first page.
    pub fn refresh(&self, q: &Value) -> Result<Value> {
        summary(q, &["investigation", "since"])?;
        self.read(false, |f| {
            let p = f.page(q)?;
            let since = q["since"]
                .as_u64()
                .filter(|x| *x <= p.view)
                .ok_or_else(invalid)?;
            f.resolve(&json!({"kind":"investigation","id":q["investigation"],"view":since}))?;
            f.section(q, p, "changes")
        })
    }
}

impl Frame<'_> {
    fn resume(&self, q: &Value, section: Option<&str>) -> Result<Value> {
        self.authorize(q)?;

        let p = self.page(q)?;
        let r = json!({"kind":"investigation","id":q["investigation"],"view":p.view});
        let home = self.resolve(&r)?;
        let mut answer = json!({"ref":r,"view":p.view,"name":home["name"],"liveness":"unchecked","order":SECTIONS});
        if size(&answer) > 1300 && self.summary {
            answer["name"] = json!({"details":"open"});
        }
        if let Some(s) = section {
            return self.section(q, p, s);
        }
        let mut left = 3;
        for s in SECTIONS {
            let mut sub = q.clone();
            sub["section"] = json!(s);
            let route = self.encode(&sub, &p)?;
            let mut part = match self.section(&sub, p.clone(), s) {
                Ok(v) => v,
                Err(Error::Limit(reason)) => {
                    json!({"search":"partial","reasons":[reason],"more":"unknown","items":[]})
                }
                Err(Error::Sqlite(rusqlite::Error::SqliteFailure(e, _)))
                    if e.code == rusqlite::ErrorCode::OperationInterrupted =>
                {
                    if let Err(Error::Interrupted(s)) = self.check() {
                        return Err(Error::Interrupted(s));
                    }
                    json!({"search":"partial","reasons":["deadline"],"more":"unknown","items":[]})
                }
                Err(e) => return Err(e),
            };
            part["browse"] = json!(route);
            let items = part["items"].as_array_mut().unwrap();
            let old = items.len();
            items.truncate(left);
            for item in items.iter_mut() {
                if size(item) > 490 {
                    page::compact(item);
                }
            }
            left -= items.len();
            if items.len() != old {
                part["more"] = json!("yes");
            }
            answer[s] = part;
        }
        if size(&answer) > 3700 {
            for section in SECTIONS.into_iter().rev() {
                if size(&answer) <= 3700 {
                    break;
                }
                if !answer[section]["items"].as_array().unwrap().is_empty() {
                    answer[section]["items"] = json!([]);
                    answer[section]["more"] = json!("yes");
                }
            }
        }
        Ok(answer)
    }

    fn section(&self, q: &Value, mut page: Page, s: &str) -> Result<Value> {
        let changes = s == "changes";
        let query = match s {
            "effects" => include_str!("continuity/effects.sql"),
            "disputes" => include_str!("continuity/disputes.sql"),
            "disposition" => include_str!("continuity/disposition.sql"),
            "questions" => include_str!("continuity/questions.sql"),
            "evidence" => include_str!("continuity/evidence.sql"),
            "changes" => include_str!("continuity/changes.sql"),
            _ => return Err(invalid()),
        };
        let sign = if changes { "" } else { "-" };
        let sql = format!(
            "{MEMBERS}, hits(rev,kind,run,source,extra,id) AS ({query})
         SELECT {sign}rev,kind,run,source,extra,id FROM hits WHERE rev>?3 AND rev<=?2
         AND ({sign}rev,kind,run,source,extra,id)>(?4,?5,?6,?7,?8,?9)
         ORDER BY 1,2,3,4,5,6 LIMIT ?10"
        );
        let start = Key(
            i64::MIN,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        );
        let k = page.after.as_ref().unwrap_or(&start);
        let n = if self.summary { 3 } else { 64 };
        let mut stmt = self.db.prepare_cached(&sql)?;
        let mut rows = stmt.query(params![
            q["investigation"].as_str(),
            page.view,
            q["since"].as_i64().unwrap_or(-1),
            k.0,
            k.1,
            k.2,
            k.3,
            k.4,
            k.5,
            n + 1
        ])?;
        let mut answer =
            json!({"view":page.view,"items":[],"more":"no","search":"complete","reasons":[]});
        if changes {
            answer["since"] = q["since"].clone();
        }
        if self.summary {
            answer["browse"] = json!(self.encode(q, &page)?);
        }
        let mut items = Vec::new();
        let mut keys = Vec::new();
        while let Some(row) = rows.next()? {
            let key = Key(
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            );
            self.charge(serde_json::to_vec(&key)?.len())?;
            let revision = key.0.unsigned_abs();
            let view = if changes { revision } else { page.view };
            let r = key.reference(view);
            self.permit(&r)?;
            if items.len() == n {
                answer["more"] = json!("yes");
                break;
            }
            let (data, _) = self.data(&r)?;
            let mut item = if changes {
                let mut change = json!({"revision":revision,"ref":r});
                for field in ["kind", "state", "replaces", "closed", "cutoff", "corrects"] {
                    if let Some(v) = data.get(field) {
                        change[field] = v.clone();
                    }
                }
                if data["kind"] == "capability" {
                    change["action"] = data["body"]["action"].clone();
                }
                change
            } else if s == "effects" {
                json!({"revision":revision,"ref":r,"state":data.get("state").cloned().unwrap_or(json!("unclaimed")),"cleanup_pending":data["result"]["cleanup_pending"],"as_of":view})
            } else {
                self.item(&r, &data, revision, view, q)?
                    .ok_or_else(invalid)?
            };
            if !changes {
                if let Some(links) = data.get("links") {
                    item["links"] = links.clone();
                }
                let action = if s == "effects" {
                    "inspect effect"
                } else if s == "disputes" || item["disputed"] == true {
                    "inspect conflict"
                } else if item["coverage"] == "unobserved" {
                    "obtain missing input"
                } else {
                    "open evidence"
                };
                item["action"] = json!({"kind":action,"ref":r});
            }
            keys.push(key);
            items.push(item);
        }
        let total = items.len();
        let count = pack(&mut answer, items, if self.summary { 4096 } else { 61000 });
        if count < total {
            answer["more"] = json!("yes");
        }
        if !self.summary && answer["more"] != "no" && count > 0 {
            page.after = Some(keys[count - 1].clone());
            answer["continuation"] = json!(self.encode(q, &page)?);
        }
        if answer["more"] != "no" && count == 0 {
            partial(&mut answer, "result size");
        }
        if s == "disposition" && total == 0 && page.after.is_none() {
            answer["state"] = json!("undecided");
        }
        Ok(answer)
    }
}
