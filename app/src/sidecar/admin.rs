//! offline operations acquire the project's exclusive lease themselves.
//! holding an ordinary project handle here would block that acquisition.
use super::{Result, only, state::State, text};
use hunin_core::{
    knowledge::Store,
    project::{Project, ProjectBinding, ScratchArea},
};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn edit(project: &Project, a: &Value) -> Result<Value> {
    let d = &a["details"];
    only(d, "revision metadata")?;
    let expected = d["revision"].as_u64().ok_or("expected reviewed revision")?;
    let metadata = d.get("metadata").ok_or("missing metadata")?;
    let revision = project.set_metadata_at(expected, metadata.clone())?;
    Ok(json!({"status":"committed","receipt":{"revision":revision}}))
}

pub(super) fn admin(
    root: &Path,
    b: &ProjectBinding,
    a: &Value,
    state: &mut State,
) -> Result<Value> {
    let action = text(a, "action")?;
    let key = text(a, "request_id")?;
    let empty = json!({});
    let d = a.get("details").unwrap_or(&empty);
    let view = || d["revision"].as_u64().ok_or("expected reviewed revision");
    let mut receipt = json!({"action":action,"request_id":key});
    let revision = match action {
        "advance_index" | "rebuild_index" => {
            only(d, "")?;
            let store = Store::new(Project::open_bound(root, b)?);
            let progress = store.maintain(action == "rebuild_index")?;
            receipt["index"] = json!({"generation":progress.generation.to_string(),"cutoff":progress.cutoff,"complete":progress.complete});
            store.project().revision()?
        }
        "discard_scratch" => {
            only(d, "revision scratch")?;
            let s = &d["scratch"];
            only(s, "name files bytes")?;
            let area = ScratchArea {
                name: text(s, "name")?.into(),
                files: s["files"].as_u64().ok_or("file count")?,
                bytes: s["bytes"].as_u64().ok_or("byte count")?,
            };
            Project::discard_scratch(root, b, view()?, &area)?;
            receipt["scratch"] = json!(area);
            view()?
        }
        "retire_project" => {
            only(d, "revision")?;
            Project::retire(root, b, view()?)?;
            receipt["retirement"] = json!(key);
            view()?
        }
        "purge_retired" => {
            only(d, "revision retirement")?;
            let retired = text(d, "retirement")?;
            let previous = state
                .receipt(retired)?
                .ok_or("missing retirement receipt")?;
            let r = &previous["receipt"];
            if previous["status"] != "committed"
                || r["action"] != "retire_project"
                || r["retirement"] != retired
                || r["revision"] != view()?
            {
                return Err("retirement identity conflict".into());
            }
            Project::purge_retired(root, b, view()?)?;
            state.purge(key)?;
            receipt["retirement"] = json!(retired);
            view()?
        }
        _ => return Err("unknown administrative action".into()),
    };
    receipt["revision"] = json!(revision);
    Ok(json!({"status":"committed","receipt":receipt}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn purge_requires_a_distinct_reviewed_retirement_and_cannot_affect_a_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let project = Project::create(root, "fixture").unwrap();
        let b = project.binding();
        let view = project.revision().unwrap();
        drop(project);
        let mut state = State::writer(root, Some(&b)).unwrap();
        let retire =
            json!({"request_id":"retire","action":"retire_project","details":{"revision":view}});
        state.reserve("maintain", &retire).unwrap();
        let reply = admin(root, &b, &retire, &mut state).unwrap();
        state.record("retire", &reply).unwrap();
        let replacement = Project::create(root, "fixture").unwrap();
        let replacement_id = replacement.binding();
        drop(replacement);
        let mut purge = json!({"request_id":"purge","action":"purge_retired","details":{"revision":view,"retirement":"wrong"}});
        assert!(admin(root, &b, &purge, &mut state).is_err());
        purge["details"]["retirement"] = json!("retire");
        state.reserve("maintain", &purge).unwrap();
        let result = admin(root, &b, &purge, &mut state).unwrap();
        state.record("purge", &result).unwrap();
        assert!(state.receipt("retire").unwrap().is_none());
        assert_eq!(state.receipt("purge").unwrap(), Some(result));
        assert!(Project::open_read_only(root, &replacement_id).is_ok());
    }
}
