mod artifacts;
mod calculations;
mod save;
mod selections;
mod transfer;

use hunin_app::knowledge::{Calculation, select_ad_hoc};
use hunin_core::{
    compare::CheckOutcome,
    project::{Project, Reference},
    query::QueryControl,
    records::{FieldSchema, FieldType, Record, RecordSchema, SourceDefinition, SourceHandle},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn project() -> (tempfile::TempDir, Project, Reference) {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "performance").unwrap();
    let i = p
        .create_investigation("i", "measurement", json!({}))
        .unwrap();
    (dir, p, i)
}

fn source(p: &Project, run: &Reference, id: &str) -> SourceHandle {
    let source = p
        .register_source(
            run,
            SourceDefinition {
                id: id.into(),
                target: None,
                schemas: vec![RecordSchema {
                    name: "event".into(),
                    version: 1,
                    fields: BTreeMap::from([(
                        "n".into(),
                        FieldSchema {
                            kind: FieldType::Unsigned,
                            required: true,
                            unit: Some("ns".into()),
                            meaning: "duration".into(),
                        },
                    )]),
                    description: "one row per event".into(),
                }],
                clocks: vec![],
                interpretation: "trace/1".into(),
                metadata: json!({}),
            },
        )
        .unwrap();
    source.ready(json!({})).unwrap();
    source
}

fn record(n: u64) -> Record {
    Record {
        id: n.to_string(),
        schema: "event".into(),
        schema_version: 1,
        subject: "event".into(),
        time: None,
        function: None,
        location: None,
        operation: None,
        payload: json!({"n":n}),
    }
}

fn spec(method: &str) -> Value {
    let mut q = json!({"derive":method,"source":"trace","schema":"event","version":1,"where":{},
        "population":"one observed interval","boundary":"start to end","unit":"count"});
    if method != "count" {
        q["field"] = json!("n");
        q["unit"] = json!("ns");
    }
    q
}

fn close(s: &SourceHandle) -> u64 {
    s.close(json!({"complete":true,"exhaustive":true})).unwrap()
}
