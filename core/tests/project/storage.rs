use hunin_core::records::{FieldSchema, FieldType};
use hunin_core::{
    control::{Controller, RunIntent},
    project::{Error, Project},
    records::{Record, RecordSchema, SourceDefinition},
};
use serde_json::json;
use std::fs;

#[test]
fn administrative_inventory_accounts_for_payloads_and_incomplete_work_without_recovery() {
    let root = tempfile::tempdir().unwrap();
    let p = Project::create(root.path(), "p").unwrap();
    let i = p.create_investigation("i", "test", json!({})).unwrap();
    let r = p.create_run(&i, "r", json!({})).unwrap();
    let s = p
        .register_source(
            &r,
            SourceDefinition {
                id: "counter".into(),
                target: None,
                schemas: vec![RecordSchema {
                    name: "event".into(),
                    version: 1,
                    description: "output".into(),
                    fields: [(
                        "count".to_owned(),
                        FieldSchema {
                            kind: FieldType::Unsigned,
                            required: true,
                            unit: Some("items".into()),
                            meaning: "counter".into(),
                        },
                    )]
                    .into(),
                }],
                clocks: vec![],
                interpretation: "test".into(),
                metadata: json!({}),
            },
        )
        .unwrap();
    s.append(&[Record {
        id: "one".into(),
        schema: "event".into(),
        schema_version: 1,
        subject: "work".into(),
        time: None,
        function: None,
        location: None,
        operation: None,
        payload: json!({"count":123}),
    }])
    .unwrap();
    let area = p.directory().join("tmp/capture-test/a");
    fs::create_dir_all(&area).unwrap();
    fs::write(area.join("log"), [0; 128]).unwrap();
    let c = Controller::new(p.clone());
    let key = c
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Launch {
                run: r.clone(),
                arguments: json!({}),
            },
        )
        .unwrap()
        .outcome
        .request;
    c.dispatch(&key).unwrap();
    c.interrupted(&key).unwrap();
    let rev = p.revision().unwrap();
    let report = Project::open_read_only(root.path(), &p.binding())
        .unwrap()
        .storage_report()
        .unwrap();
    assert_eq!(report.revision, rev);
    assert_eq!(p.revision().unwrap(), rev);
    assert_eq!(
        (
            report.investigations,
            report.runs,
            report.records,
            report.open_sources
        ),
        (1, 1, 1, 1)
    );
    assert_eq!(report.unresolved, 1);
    assert!(report.effects[0].cleanup_pending);
    assert_eq!(report.effects[0].id, key.id);
    assert_eq!(report.scratch[0].bytes, 128);
    assert_eq!(report.scratch[0].files, 1);
    assert_eq!(
        report.record_body_bytes,
        report.largest_sources[0].body_bytes
    );
    assert!(report.database_bytes > 0 && report.record_body_bytes > 0);
    assert_eq!(report.largest_sources[0].source, "counter");
    c.reconcile(&key, json!({"exited":true}), true).unwrap();
    s.close(json!({})).unwrap();
    let report = p.storage_report().unwrap();
    assert_eq!(
        (report.unresolved, report.owners, report.open_sources),
        (0, 0, 0)
    );
}

#[test]
fn cleanup_requires_exclusive_access_and_the_reviewed_area() {
    let root = tempfile::tempdir().unwrap();
    let p = Project::create(root.path(), "p").unwrap();
    let path = p.directory().join("tmp/capture-test");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("probe"), "payload").unwrap();
    let report = p.storage_report().unwrap();
    let area = &report.scratch[0];
    let clear = || Project::discard_scratch(root.path(), &report.binding, report.revision, area);
    assert!(matches!(clear(), Err(Error::Conflict(reason)) if reason == "project is in use"));
    let reader = Project::open_read_only(root.path(), &p.binding()).unwrap();
    drop(p);
    assert!(matches!(clear(), Err(Error::Conflict(reason)) if reason == "project is in use"));
    drop(reader);
    fs::write(path.join("probe"), "changed size").unwrap();
    assert!(
        matches!(clear(), Err(Error::Conflict(reason)) if reason == "unknown or changed capture area")
    );
    fs::write(path.join("probe"), "payload").unwrap();
    let mut other = area.clone();
    other.name = "capture-test/../../".into();
    assert!(matches!(
        Project::discard_scratch(root.path(), &report.binding, report.revision, &other),
        Err(Error::Conflict(reason)) if reason == "unknown or changed capture area"
    ));
    assert!(path.exists());
    clear().unwrap();
    assert!(!path.exists());
    assert!(
        Project::open_bound(root.path(), &report.binding)
            .unwrap()
            .storage_report()
            .unwrap()
            .scratch
            .is_empty()
    );
}

#[test]
fn retirement_is_pinned_to_the_reviewed_revision_and_purge_never_follows_replacement() {
    let root = tempfile::tempdir().unwrap();
    let p = Project::create(root.path(), "p").unwrap();
    let binding = p.binding();
    let directory = p.directory().to_owned();
    p.set_metadata(json!({"a":1})).unwrap();
    let rev = p.revision().unwrap();
    let retire = || Project::retire(root.path(), &binding, rev);
    let purge = || Project::purge_retired(root.path(), &binding, rev);
    assert!(retire().is_err());
    drop(p);
    assert!(purge().is_err());
    assert!(Project::retire(root.path(), &binding, 0).is_err());
    fs::write(directory.join("unmanaged"), "other").unwrap();
    assert!(retire().is_err());
    fs::remove_file(directory.join("unmanaged")).unwrap();
    fs::create_dir(directory.join("tmp/capture-a")).unwrap();
    assert!(retire().is_err());
    fs::remove_dir(directory.join("tmp/capture-a")).unwrap();
    retire().unwrap();
    assert!(
        Project::discover(root.path(), None, 10, |_| true)
            .unwrap()
            .items
            .is_empty()
    );
    assert!(Project::open_bound(root.path(), &binding).is_err());
    assert!(!directory.exists());
    let q = Project::create(root.path(), "p").unwrap();
    let fresh = q.binding();
    assert_ne!(fresh, binding);
    drop(q);
    retire().unwrap();
    assert!(Project::purge_retired(root.path(), &binding, rev + 1).is_err());
    purge().unwrap();
    assert!(purge().is_err());
    assert!(retire().is_err());
    assert!(Project::open_bound(root.path(), &fresh).is_ok());
    assert!(Project::open_read_only(root.path(), &binding).is_err());
}

#[test]
fn unresolved_dispatch_blocks_retirement_until_reconciled() {
    let root = tempfile::tempdir().unwrap();
    let p = Project::create(root.path(), "p").unwrap();
    let binding = p.binding();
    let i = p.create_investigation("i", "test", json!({})).unwrap();
    let r = p.create_run(&i, "r", json!({})).unwrap();
    let c = Controller::new(p.clone());
    let key = c
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Launch {
                run: r.clone(),
                arguments: json!({}),
            },
        )
        .unwrap()
        .outcome
        .request;
    let generation = c.dispatch(&key).unwrap().generation;
    let rev = p.revision().unwrap();
    drop((p, c));
    assert!(Project::retire(root.path(), &binding, rev).is_err());
    let p = Project::open_bound(root.path(), &binding).unwrap();
    let rev = p.revision().unwrap();
    drop(p);
    assert!(Project::retire(root.path(), &binding, rev).is_err());
    let p = Project::open_bound(root.path(), &binding).unwrap();
    let controller = Controller::new(p.clone());
    let review = |cleanup_complete| RunIntent::Reconcile {
        request: key.clone(),
        generation,
        view: p.revision().unwrap(),
        evidence: json!({"exited":cleanup_complete}),
        cleanup_complete,
    };
    let first = Project::new_id().unwrap();
    let pending = review(false);
    controller.submit_known(&first, pending.clone()).unwrap();
    let report = p.storage_report().unwrap();
    assert_eq!(report.unresolved, 1);
    assert_eq!(report.effects[0].id, key.id);
    controller
        .submit_known(&Project::new_id().unwrap(), review(true))
        .unwrap();
    let prior = controller.submit_known(&first, pending).unwrap();
    assert!(!prior.newly_accepted);
    assert_eq!(prior.outcome.result.unwrap()["cleanup_pending"], true);
    let report = p.storage_report().unwrap();
    assert_eq!(report.unresolved, 0);
    assert!(report.effects.is_empty());
    let rev = p.revision().unwrap();
    drop((p, controller));
    Project::retire(root.path(), &binding, rev).unwrap();
    Project::purge_retired(root.path(), &binding, rev).unwrap();
}

#[cfg(unix)]
#[test]
fn linked_scratch_and_retirement_destinations_are_rejected() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let p = Project::create(root.path(), "p").unwrap();
    let binding = p.binding();
    let link = p.directory().join("tmp/capture-linked");
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("safe"), b"ok").unwrap();
    symlink(outside.path(), &link).unwrap();
    assert!(p.storage_report().is_err());
    drop(p);
    assert!(Project::retire(root.path(), &binding, 0).is_err());
    fs::remove_file(link).unwrap();
    let store = serde_json::to_value(&binding).unwrap();
    let dst = root.path().join("projects").join(format!(
        ".retired-p-{}",
        store["store_id"].as_str().unwrap()
    ));
    symlink(outside.path(), dst).unwrap();
    assert!(Project::retire(root.path(), &binding, 0).is_err());
    assert!(Project::purge_retired(root.path(), &binding, 0).is_err());
    assert_eq!(fs::read(outside.path().join("safe")).unwrap(), b"ok");
}
