use super::{Config, Result, State, single, spawn, text};
use hunin_core::knowledge::Store;
use serde_json::{Value, json};
use std::path::Path;

fn unsuccessful(v: &Value) -> bool {
    match v {
        Value::Array(items) => items.iter().any(unsuccessful),
        Value::Object(fields) => fields.iter().any(|(k, x)| match k.as_str() {
            "conflict" | "disputed" => *x == true,
            "verdict" | "outcome" | "result" if x.is_string() => matches!(
                x.as_str(),
                Some("missing" | "failed" | "disputed" | "incomplete")
            ),
            _ => unsuccessful(x),
        }),
        _ => false,
    }
}
fn success(r: &Value) -> bool {
    r["status"] == "terminal"
        && r["phase"] == "succeeded"
        && r["data"]["collection_complete"] != false
        && r["data"]["cleanup_pending"] != true
        && r["checks"]["status"] != "unavailable"
        && !unsuccessful(&r["checks"])
        && r["checks"]["outputs"]["schemas"]
            .as_object()
            .is_none_or(|o| o.values().all(|s| s["complete"] == true))
}
pub(in crate::sidecar) fn progress(s: &State, id: &str) -> Result<Value> {
    let a = s.get("group", id)?.ok_or("group not found")?;
    let mut trials = vec![];
    for child in a["intent"]["trials"].as_array().ok_or("trials")? {
        let key = text(child, "request_id")?;
        let result = s.receipt(key)?.ok_or("missing reservation")?;
        trials.push(json!({"request_id":key,"run":result["receipt"]["run"],"phase":result["phase"],"status":result["status"]}));
    }
    let mut answer = s.receipt(id)?.ok_or("group not found")?;
    answer["data"] = json!({"trials":trials});
    Ok(answer)
}

pub(in crate::sidecar) fn control(path: &Path, s: &State, a: &Value) -> Result<Value> {
    let id = text(a, "coordination")?;
    let submitted = s.get("group", id)?.ok_or("group not found")?;
    if a["action"] == "stop_admission" {
        s.put("stop", id, &json!(true))?;
    } else {
        let prior = s.receipt(id)?.ok_or("unknown coordination")?;
        if prior["phase"] != "stopped" && prior["status"] != "uncertain" {
            return Err("busy".into());
        }
        let trials = submitted["intent"]["trials"].as_array().ok_or("trials")?;
        let mut remaining = false;
        for t in trials {
            let r = s
                .receipt(text(t, "request_id")?)?
                .ok_or("missing reservation")?;
            if r["phase"] == "unstarted" {
                remaining = true
            } else if !success(&r) || remaining {
                return Err("conflict: unresolved or failed trial".into());
            }
        }
        if !remaining {
            return Err("conflict: no unstarted trials".into());
        }
        if s.get("stop", id)?.is_some() {
            s.remove("stop", id)?
        }
        spawn(path, s, &submitted, None)?;
    }
    Ok(json!({"status":"committed","receipt":{"coordination":id,"action":a["action"]}}))
}

pub(super) fn run(path: &Path, s: &State, store: &Store, a: &Value) -> Result<Value> {
    let id = text(a, "request_id")?;
    let mut answer =
        json!({"status":"pending","receipt":{"request_id":id,"coordination":id},"phase":"running"});
    s.record(id, &answer)?;
    for t in a["intent"]["trials"].as_array().ok_or("trials")? {
        let key = text(t, "request_id")?;
        let prior = s.receipt(key)?.ok_or("missing trial")?;
        if success(&prior) {
            continue;
        }
        if prior["phase"] != "unstarted" {
            return Err("unresolved child".into());
        }
        let mut trial = t.clone();
        trial["project"] = a["project"].clone();
        let cfg = Config::load(path)?;
        if !cfg.permits("hunin_measure", "ordered")
            || cfg.authorize("hunin_measure", &trial).is_err()
            || !s.admit(id, key)?
        {
            answer["phase"] = json!("stopped");
            return Ok(answer);
        }
        let mut r = single(path, s, store, &trial).unwrap_or_else(crate::sidecar::error);
        r["receipt"]["coordination"] = json!(id);
        r["receipt"]["request_id"] = json!(key);
        s.record(key, &r)?;
        if !success(&r) {
            answer["status"] = json!(if r["status"] == "uncertain" {
                "uncertain"
            } else {
                "terminal"
            });
            answer["phase"] = json!("stopped");
            return Ok(answer);
        }
    }
    answer["status"] = json!("terminal");
    answer["phase"] = json!("succeeded");
    Ok(answer)
}
