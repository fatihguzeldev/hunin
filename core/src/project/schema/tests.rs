use super::{Connection, DATABASE_VERSION, Error, Project, Result};
use crate::project::revision;
use serde_json::json;

fn remove_v5(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DROP INDEX search_launches; DROP INDEX search_runs; DROP INDEX search_run_names;
         DROP INDEX search_inquiries; DROP INDEX search_source_declarations_v2;
         DROP TABLE search_postings; DROP TABLE search_state;
         DROP TRIGGER request_insert; DROP TRIGGER request_update;
         DROP TABLE changed_requests; DROP TABLE knowledge_controls;
         DROP TABLE knowledge_meta; DROP TABLE knowledge_edges;
         DROP TABLE knowledge_heads; DROP TABLE knowledge_receipts;
         DROP TABLE knowledge_entries;
         PRAGMA user_version=4;",
    )?;
    Ok(())
}

fn remove_v4(db: &Connection) -> Result<()> {
    remove_v5(db)?;
    db.execute_batch(
        "DROP INDEX runs_by_investigation;
         DROP INDEX requests_in_run;
         ALTER TABLE project_info DROP COLUMN store_id;
         ALTER TABLE runs DROP COLUMN created_at_ms;
         ALTER TABLE runs DROP COLUMN label;
         ALTER TABLE control_requests DROP COLUMN created_revision;
         ALTER TABLE control_requests DROP COLUMN intent_hash;
         PRAGMA user_version=3;",
    )?;
    Ok(())
}

#[test]
fn upgrading_v3_preserves_owner_witness_and_does_not_invent_history() {
    use crate::control::{Action, Controller, RequestId};
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let inv = p.create_investigation("i", "test", json!({})).unwrap();
    let run = p.create_run(&inv, "r", json!({})).unwrap();
    let key = RequestId {
        project: "p".into(),
        caller: "legacy".into(),
        id: "start".into(),
    };
    let c = Controller::new(p.clone());
    c.accept(&key, &run, Action::Launch, json!({})).unwrap();
    c.dispatch(&key).unwrap();
    p.with_connection(|db| remove_v4(db)).unwrap();
    assert!(matches!(
        Project::open(dir.path(), "p"),
        Err(Error::Conflict(_))
    ));
    drop(c);
    drop(p);
    let migrated = Project::open(dir.path(), "p").unwrap();
    let status = Controller::new(migrated.clone()).lookup(&key).unwrap();
    assert_eq!(status.state, "uncertain");
    assert_eq!(status.result.unwrap()["cleanup_pending"], true);
    migrated
        .with_connection(|db| {
            let old: bool = db.query_row(
                "SELECT created_at_ms IS NULL AND label IS NULL FROM runs",
                [],
                |row| row.get(0),
            )?;
            assert!(old);
            Ok(())
        })
        .unwrap();
}

#[test]
fn legacy_dispatch_without_an_owner_witness_remains_explicitly_unknown() {
    use crate::control::{Action, Controller, RequestId};
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let investigation = project
        .create_investigation("i", "legacy", json!({}))
        .unwrap();
    let run = project.create_run(&investigation, "r", json!({})).unwrap();
    let request = RequestId {
        project: "p".into(),
        caller: "agent".into(),
        id: "work".into(),
    };
    let control = Controller::new(project.clone());
    control
        .accept(&request, &run, Action::Launch, json!({}))
        .unwrap();
    control.dispatch(&request).unwrap();
    project
        .with_connection(|db| {
            remove_v4(db)?;
            db.execute_batch(
                "DROP TABLE owned_sources;
                 DROP TABLE control_owners;
                 DROP INDEX control_requests_by_run;
                 PRAGMA user_version=2",
            )?;
            Ok(())
        })
        .unwrap();
    drop(control);
    drop(project);
    let controller = Controller::new(Project::open(dir.path(), "p").unwrap());
    let old = controller.lookup(&request).unwrap();
    assert_eq!(old.state, "dispatched");
    assert_eq!(old.result.unwrap()["owner_liveness"], "unknown");
    assert!(controller.dispatch(&request).is_err());
}

#[test]
fn prior_catalog_schema_migrates_atomically_and_preserves_identity() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let investigation = project
        .create_investigation("i", "retained", json!({"known":true}))
        .unwrap();
    project.create_run(&investigation, "r", json!({})).unwrap();
    let before = project.revision().unwrap();
    project
        .with_connection(|connection| {
            remove_v4(connection)?;
            connection.execute_batch(
                "DROP INDEX records_run;
                 ALTER TABLE investigations DROP COLUMN created_revision;
                 ALTER TABLE runs DROP COLUMN created_revision;
                 ALTER TABLE targets DROP COLUMN created_revision;
                 ALTER TABLE sources DROP COLUMN created_revision;
                 PRAGMA user_version=1;",
            )?;
            Ok(())
        })
        .unwrap();
    drop(project);
    let reopened = Project::open(directory.path(), "p").unwrap();
    assert_eq!(reopened.revision().unwrap(), before + 1);
    let history = crate::knowledge::Store::new(reopened.clone());
    assert!(
        history
            .resolve(&json!({"kind":"run","id":"r","view":0}))
            .is_err()
    );
    let migrated = history
        .resolve(&json!({"kind":"run","id":"r","view":before+1}))
        .unwrap();
    assert!(migrated["revision"].is_null());
    let page = reopened
        .investigations(crate::query::QueryLimits::default(), None)
        .unwrap();
    assert_eq!(
        page.items[0].metadata.value.as_ref().unwrap()["known"],
        true
    );
    assert_eq!(
        reopened
            .runs(&investigation, crate::query::QueryLimits::default(), None)
            .unwrap()
            .items[0]
            .reference
            .id,
        "r"
    );
    reopened
        .with_connection(|connection| {
            assert_eq!(
                connection.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?,
                DATABASE_VERSION
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn interrupted_upgrade_preserves_legacy_evidence_without_backdating_outcomes() {
    use crate::{
        control::{Controller, Investigation, NewRun, RunIntent, RunRequest, Submission},
        knowledge::Store,
    };
    let root = tempfile::tempdir().unwrap();
    let p = Project::create(root.path(), "p").unwrap();
    let binding = p.binding();
    let control = Controller::new(p.clone());
    let launch = || {
        let request = RunRequest {
            project: p.binding(),
            request_id: Some(Project::new_id().unwrap()),
            intent: RunIntent::Capture {
                run: NewRun {
                    investigation: Investigation::New {
                        name: "same".into(),
                        metadata: json!({}),
                    },
                    conditions: json!({}),
                    label: Some("same".into()),
                },
                arguments: json!({}),
            },
        };
        let Submission::Accepted(first) = control.submit(request).unwrap() else {
            panic!()
        };
        control.dispatch(&first.outcome.request).unwrap()
    };
    let completed = launch();
    control
        .complete(
            &completed.request,
            completed.generation,
            true,
            json!({"count":3}),
        )
        .unwrap();
    let active = launch();
    let before = p.revision().unwrap();
    let path = p.directory().join("project.sqlite");
    p.with_connection(|db| {
        remove_v5(db)?;
        db.execute_batch(
            "CREATE TRIGGER interrupt BEFORE UPDATE ON project_info
             BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )?;
        Ok(())
    })
    .unwrap();
    drop(control);
    drop(p);
    assert_eq!(
        Project::discover(root.path(), None, 1, |_| true)
            .unwrap()
            .items,
        ["p"]
    );
    assert!(Project::open_read_only(root.path(), &binding).is_err());
    assert!(Project::open_bound(root.path(), &binding).is_err());
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        4
    );
    assert_eq!(revision(&db).unwrap(), before);
    assert!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='knowledge_entries')",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap()
    );
    db.execute_batch("DROP TRIGGER interrupt;").unwrap();
    drop(db);
    let store = Store::new(Project::open_bound(root.path(), &binding).unwrap());
    assert!(store.launch(&active.run, before).unwrap().is_none());
    assert!(store.launch(&completed.run, before).unwrap().is_none());
    let legacy = store.launch(&active.run, before + 1).unwrap().unwrap();
    assert_eq!(legacy["state"], "dispatched");
    assert_eq!(legacy["id"], active.request.id);
    let done = store.launch(&completed.run, before + 1).unwrap().unwrap();
    assert_eq!(done["result"]["count"], 3);
    assert_eq!(done["id"], completed.request.id);
    assert_eq!(
        store.launch(&active.run, before + 2).unwrap().unwrap()["state"],
        "uncertain"
    );
    assert!(store.receipts(None, None, None, 64).unwrap().is_empty());
}
