use super::*;
use crate::clocks::TimeBounds;

fn temporal(reply: &mut Value, items: &[Value]) {
    let unresolved = |reason: &str| json!({"state":"unresolved","reason":reason});
    let mut last = unresolved("incomplete candidates");
    let mut latest = last.clone();
    if reply["search"] == "complete" && reply["more"] == "no" {
        let observations: Vec<_> = items.iter().filter(|i| i["kind"] == "record").collect();
        if let Some(first) = observations.first() {
            last = json!({"revision":first["revision"],"refs":observations.iter().take_while(|v|v["revision"]==first["revision"]).map(|i|&i["ref"]).collect::<Vec<_>>()});
            latest = unresolved("missing interval or unrelated clocks");
            let intervals: Option<Vec<_>> = observations
                .iter()
                .map(|i| {
                    let t = &i["time"];
                    if i["ref"]["run"] != first["ref"]["run"]
                        || i["ref"]["source"] != first["ref"]["source"]
                        || t["clock"] != first["time"]["clock"]
                    {
                        return None;
                    }
                    let u = i128::from(t["uncertainty"].as_u64()?);
                    TimeBounds::new(
                        i128::from(t["start"].as_i64()?) - u,
                        i128::from(t["end"].as_i64()?) + u,
                    )
                    .ok()
                })
                .collect();
            if let Some(bounds) = intervals {
                latest = unresolved("overlapping intervals");
                if let Some((n, _)) = bounds.iter().enumerate().find(|(i, b)| {
                    bounds
                        .iter()
                        .enumerate()
                        .all(|(j, a)| *i == j || a.certainly_before(**b))
                }) {
                    latest = json!({"ref":observations[n]["ref"],"basis":"source clock"});
                }
            }
        } else {
            return;
        }
    }
    reply["last_recorded"] = if size(&last) > 800 {
        unresolved("ties exceed display limit")
    } else {
        last
    };
    reply["most_recently_observed"] = latest;
}

pub(super) fn rank(reply: &mut Value, items: &mut Vec<Value>, q: &Value) {
    items.sort_by_key(|i| std::cmp::Reverse(i["revision"].as_u64()));
    temporal(reply, items);
    items.sort_by_key(|i| {
        let class = match (i["kind"].as_str(), i["method"].as_str()) {
            (Some("selection"), Some("comparison" | "compare")) => 0,
            (Some("selection" | "record"), _) => 1,
            _ => 2,
        };
        let state = match i["applicability"]["state"].as_str() {
            Some("matched") => 0,
            Some("changed") => 2,
            _ => 1,
        };
        (class, if q.get("use").is_some() { state } else { 0 })
    });
    if items.len() > 3 {
        reply["more"] = json!("yes");
        let mut chosen = vec![items.remove(0)];
        if let Some(n) = items
            .iter()
            .enumerate()
            .filter(|(_, x)| {
                x["failed"] == true
                    || x["pending"] == true
                    || matches!(
                        x["coverage"].as_str(),
                        Some("unobserved" | "partial" | "incomplete")
                    )
            })
            .max_by_key(|(_, x)| x["revision"].as_u64())
            .map(|(index, _)| index)
        {
            chosen.push(items.remove(n));
        }
        if let Some(n) = items
            .iter()
            .position(|x| x["disputed"] == true || x["state"] == "open")
        {
            chosen.push(items.remove(n));
        }
        chosen.extend(items.drain(..).take(3 - chosen.len()));
        *items = chosen;
    }
}

impl Reader<'_> {
    /// The host opts in for one task and retains the set of already used facts.
    pub fn hint(&self, request: &Value, seen: &mut BTreeSet<String>) -> Option<Value> {
        if request.get("selector").is_none()
            || request.get("use").is_none()
            || request.get("target").is_none()
        {
            return None;
        }
        let result = self.search(request).ok()?;
        if result["search"] != "complete"
            || result["more"] != "no"
            || result["items"].as_array()?.len() != 1
        {
            return None;
        }
        let item = &result["items"][0];
        if item["applicability"]["state"] != "matched"
            || item["applicability"]["verified"] != true
            || item["status"] != "current"
            || item["coverage"] != "complete"
            || item["result"]["value"].is_null()
            || item["disputed"] == true
            || item["failed"] == true
            || item["limited"] != Value::Null
            || item["checks"].as_array()?.is_empty()
            || item["checks"]
                .as_array()?
                .iter()
                .any(|c| c["outcome"] != "passed")
        {
            return None;
        }
        let fact = json!({"binding":result["binding"],"ref":item["ref"],"value":item["result"]["value"],"meaning":item["meaning"],"coverage":item["coverage"]});
        (size(&fact) <= 1024
            && seen.insert(json!([result["binding"], item["ref"]["id"]]).to_string()))
        .then_some(fact)
    }
}
