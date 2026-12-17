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
