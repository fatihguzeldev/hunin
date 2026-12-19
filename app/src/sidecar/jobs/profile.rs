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

#[test]
fn cancellation_is_scoped_and_cannot_be_overwritten_by_a_late_result() {
    use crate::sidecar::Server;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    let project = Project::create(&root, "demo").unwrap();
    let binding = project.binding();
    let config = dir.path().join("config");
    std::fs::write(&config, json!({"data_root":root}).to_string()).unwrap();
    let host = Server::new(Some(config), Default::default()).unwrap();
    let mut state = State::writer(&root, Some(&binding)).unwrap();
    let id = Project::new_id().unwrap();
    let intent = json!({"kind":"profile","mode":"stacks","ref":{"kind":"run","id":"r","view":1}});
    let args = json!({"project":binding,"request_id":id,"intent":intent});
    state.reserve("measure", &args).unwrap();
    let pending = json!({"receipt":receipt(&args),"status":"pending","phase":"ranking"});
    state.record(&id, &pending).unwrap();
    let cancel = |run| {
        host.request(
            "control",
            json!({
                "project":binding,"request_id":Project::new_id().unwrap(),
                "action":"cancel","launch":id,"run":run
            }),
        )
    };
    assert_eq!(cancel("different")["status"], "error");
    assert!(state.profile_step(&id, &pending).unwrap());
    let stopped = cancel("r");
    assert_eq!(stopped["phase"], "cancel_requested", "{stopped}");
    assert!(
        !state
            .profile_step(&id, &json!({"status":"terminal","phase":"succeeded"}))
            .unwrap()
    );
    assert_eq!(
        run(&project, &state, &args).unwrap_err().to_string(),
        "cancelled"
    );
    assert_eq!(
        state.receipt(&id).unwrap().unwrap()["cancel_requested"],
        true
    );
}
