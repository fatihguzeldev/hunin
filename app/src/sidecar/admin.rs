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
            receipt["retirement"] = json!(retired);
            receipt["revision"] = json!(view()?);
            return Ok(state.finish_purge(key, receipt));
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
    fn deleted_project_stays_committed_when_journal_cleanup_fails() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cfg = root.join("host.json");
        std::fs::write(&cfg, json!({"data_root":root}).to_string()).unwrap();
        let server = || crate::sidecar::Server::new(Some(cfg.clone()), Default::default()).unwrap();
        let project = Project::create(root, "fixture").unwrap();
        let b = project.binding();
        let revision = project.revision().unwrap();
        drop(project);
        let retirement = Project::new_id().unwrap();
        let retire = json!({"project":b, "action":"retire_project","request_id":retirement,"details":{"revision":revision}});
        assert_eq!(server().request("maintain", retire)["status"], "committed");
        let conn = rusqlite::Connection::open(root.join("sidecar.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER refuse_cleanup BEFORE DELETE ON requests
            BEGIN SELECT RAISE(ABORT, 'journal cleanup failed'); END;",
        )
        .unwrap();
        let id = Project::new_id().unwrap();
        let request = json!({"project":b, "action":"purge_retired","request_id":id,
            "details":{"revision":revision,"retirement":retirement}});
        let first = server().request("maintain", request.clone());
        assert!(matches!(
            Project::purge_retired(root, &b, revision),
            Err(hunin_core::project::Error::NotFound(_))
        ));
        assert_eq!(first["status"], "committed", "{first}");
        assert_eq!(first["limits"]["host_cleanup"], "pending");
        conn.execute_batch("DROP TRIGGER refuse_cleanup").unwrap();
        let lookup = json!({"project":b,"lookup":{"action":"purge_retired","request_id":id}});
        assert_eq!(server().request("open", lookup.clone()), first);
        let replacement = Project::create(root, "fixture").unwrap().binding();
        let retry = server().request("maintain", request);
        assert_eq!(first["receipt"], retry["receipt"]);
        assert!(retry["limits"].is_null());
        assert_eq!(server().request("open", lookup), retry);
        assert!(Project::open_read_only(root, &replacement).is_ok());
        assert!(
            State::reader(root, Some(&b))
                .unwrap()
                .unwrap()
                .receipt(&retirement)
                .unwrap()
                .is_none()
        );
    }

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
