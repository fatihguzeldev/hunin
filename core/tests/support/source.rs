use hunin_core::{
    project::{Project, Reference},
    records::{
        Clock, FieldSchema, FieldType, Record, RecordSchema, RecordTime, SourceDefinition,
        SourceHandle,
    },
};
use serde_json::json;
use std::collections::BTreeMap;

pub fn prepared_source(project: &Project) -> (Reference, SourceHandle) {
    let investigation = project
        .create_investigation("investigation", "preview", json!({}))
        .unwrap();
    let run = project
        .create_run(&investigation, "run", json!({"input":"fixture"}))
        .unwrap();
    let target = project
        .register_target(&run, "target", json!({"pid":42,"start":"instance-a"}), true)
        .unwrap();
    let definition = SourceDefinition {
        id: "source".into(),
        target: Some(target),
        schemas: vec![RecordSchema {
            name: "measure".into(),
            version: 1,
            description: "controlled counter".into(),
            fields: BTreeMap::from([(
                "count".into(),
                FieldSchema {
                    kind: FieldType::Unsigned,
                    required: true,
                    unit: Some("items".into()),
                    meaning: "completed fixture items".into(),
                },
            )]),
        }],
        clocks: vec![Clock {
            id: "clock-a".into(),
            ticks_per_second: 1000,
            description: "fixture source clock".into(),
        }],
        interpretation: "measure-v1".into(),
        metadata: json!({"scope":"process"}),
    };
    let source = project.register_source(&run, definition).unwrap();
    (run, source)
}

pub fn record(id: &str, count: u64) -> Record {
    Record {
        id: id.into(),
        schema: "measure".into(),
        schema_version: 1,
        subject: "target".into(),
        time: Some(RecordTime {
            clock: "clock-a".into(),
            start: 10,
            end: Some(20),
            uncertainty: 1,
        }),
        function: Some("preparePreview".into()),
        location: Some("fixture.rs:12".into()),
        operation: Some("preview".into()),
        payload: json!({"count":count,"extra":{"preserved":true}}),
    }
}
