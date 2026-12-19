//! durable ranks belong to the host journal. no launch, run, or write
//! connection to the evidence project is needed.
use super::{Result, State, text};
use crate::sidecar::{MAX_BYTES, only};
use hunin_core::{knowledge::Store, project::Project};
use serde_json::{Value, json};

pub(in crate::sidecar) fn validate(store: &Store, intent: &Value) -> Result<()> {
    only(intent, "kind ref mode source limit")?;
    let citation = &intent["ref"];
    only(citation, "kind id view")?;
    if citation["kind"] != "run"
        || citation["view"].as_u64().is_none()
        || !matches!(text(intent, "mode")?, "hotspots" | "stacks")
    {
        return Err("expected hotspots or stacks and a pinned run reference".into());
    }
    if intent
        .get("limit")
        .is_some_and(|v| !v.as_u64().is_some_and(|n| (1..=100).contains(&n)))
    {
        return Err("profile limit must be between 1 and 100".into());
    }
    if intent.get("source").is_some() {
        text(intent, "source")?;
    }
    store.resolve(citation)?;
    Ok(())
}

pub(super) fn receipt(a: &Value) -> Value {
    json!({"kind":"profile","request_id":a["request_id"],"run":a["intent"]["ref"]["id"],"view":a["intent"]["ref"]["view"]})
}

pub(super) fn run(project: &Project, s: &State, a: &Value) -> Result<Value> {
    let intent = &a["intent"];
    let id = text(a, "request_id")?;
    let run = project.reference(text(&intent["ref"], "id")?);
    let view = intent["ref"]["view"].as_u64().ok_or("missing view")?;
    let mut progress = |rows: u64| -> Result<()> {
        let reply = json!({"status":"pending","phase":"ranking","receipt":receipt(a),"progress":{"scanned":rows}});
        if !s.profile_step(id, &reply)? {
            return Err("cancelled".into());
        }
        Ok(())
    };
    progress(0)?;
    let mut result = crate::read::profiles::profiles_with_progress(
        project,
        &run,
        view,
        intent["source"].as_str(),
        intent["mode"] == "stacks",
        intent["limit"].as_u64().unwrap_or(10) as usize,
        &mut progress,
    )?;
    result["status"] = json!("terminal");
    result["phase"] = json!("succeeded");
    result["receipt"] = receipt(a);
    // leave room for the wire representation of counters and citations.
    if serde_json::to_vec(&result)?.len() > MAX_BYTES - 4096 {
        return Err("profile reply too large, narrow source or limit".into());
    }
    Ok(result)
}
