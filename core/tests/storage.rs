use hunin_core::records::{FieldSchema, FieldType};
use hunin_core::{
    control::{Action, Controller, RequestId},
    project::Project,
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
    let key = RequestId {
        project: "p".into(),
        caller: "tester".into(),
        id: "launch".into(),
    };
    let c = Controller::new(p.clone());
    c.accept(&key, &r, Action::Launch, json!({})).unwrap();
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
    let reader = Project::open_read_only(root.path(), &p.binding()).unwrap();
    assert!(clear().is_err());
    drop(p);
    assert!(clear().is_err());
    drop(reader);
    fs::write(path.join("probe"), "changed size").unwrap();
    assert!(clear().is_err());
    fs::write(path.join("probe"), "payload").unwrap();
    let mut other = area.clone();
    other.name = "capture-test/../../".into();
    assert!(
        Project::discard_scratch(root.path(), &report.binding, report.revision, &other).is_err()
    );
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
    let key = RequestId {
        project: "p".into(),
        caller: "tester".into(),
        id: "launch".into(),
    };
    let c = Controller::new(p.clone());
    c.accept(&key, &r, Action::Launch, json!({})).unwrap();
    c.dispatch(&key).unwrap();
    let rev = p.revision().unwrap();
    drop((p, c));
    assert!(Project::retire(root.path(), &binding, rev).is_err());
    let p = Project::open_bound(root.path(), &binding).unwrap();
    let rev = p.revision().unwrap();
    drop(p);
    assert!(Project::retire(root.path(), &binding, rev).is_err());
    let p = Project::open_bound(root.path(), &binding).unwrap();
    Controller::new(p.clone())
        .reconcile(&key, json!({"exited":true}), true)
        .unwrap();
    let rev = p.revision().unwrap();
    drop(p);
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

#[test]
fn retirement_excludes_other_processes_and_a_crash_releases_the_lease() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    const CHILD: &str = "HUNIN_STORAGE_READER_FIXTURE";
    if let Some(path) = std::env::var_os(CHILD) {
        let binding =
            serde_json::from_str(&std::env::var("HUNIN_STORAGE_BINDING").unwrap()).unwrap();
        let _reader = Project::open_read_only(path, &binding).unwrap();
        println!("lease held");
        std::thread::sleep(std::time::Duration::from_secs(30));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let binding = Project::create(dir.path(), "cross").unwrap().binding();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "retirement_excludes_other_processes_and_a_crash_releases_the_lease",
            "--nocapture",
        ])
        .env(CHILD, dir.path())
        .env(
            "HUNIN_STORAGE_BINDING",
            serde_json::to_string(&binding).unwrap(),
        )
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let reader = BufReader::new(child.stdout.take().unwrap());
    assert!(reader.lines().any(|s| s.unwrap().contains("lease held")));
    let attempt = Project::retire(dir.path(), &binding, 0);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(matches!(
        attempt,
        Err(hunin_core::project::Error::Conflict(_))
    ));
    Project::retire(dir.path(), &binding, 0).unwrap();
    Project::purge_retired(dir.path(), &binding, 0).unwrap();
}
