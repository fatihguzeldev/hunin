use hunin_core::{
    project::{Error, Project, Reference},
    query::QueryLimits,
    records::{Clock, FieldSchema, FieldType, RecordSchema, SourceDefinition, SourceHandle},
};
use serde_json::json;
use std::collections::BTreeMap;
fn prepared_source(project: &Project) -> (Reference, SourceHandle) {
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

#[test]
fn reopened_catalogs_keep_snapshot_scope_status_and_bounded_values() {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let (run, source) = prepared_source(&project);
    let investigation = project.reference("investigation");
    let second = project
        .create_investigation("second", "second", json!({"detail":"🌒".repeat(30000)}))
        .unwrap();
    let limits = QueryLimits {
        max_rows: 1,
        max_bytes: 2048,
    };
    let first = project.investigations(limits, None).unwrap();
    let cursor = first.continuation.unwrap();
    project
        .create_investigation("later", "later", json!({}))
        .unwrap();
    let next = project.investigations(limits, Some(&cursor)).unwrap();
    assert_eq!(next.items[0].reference, second);
    assert!(next.continuation.is_none());
    assert!(next.items[0].metadata.value.is_none());
    assert!(serde_json::to_vec(&next).unwrap().len() <= limits.max_bytes);
    let chunk = project
        .read_value(&next.items[0].metadata.reference, 0, 1024)
        .unwrap();
    assert_eq!(chunk.bytes.len(), 1024);
    assert!(chunk.next_offset.is_some());
    assert!(matches!(
        project.runs(&investigation, limits, Some(&cursor)),
        Err(Error::Conflict(_))
    ));
    assert_eq!(
        project.runs(&investigation, limits, None).unwrap().items[0].reference,
        run
    );
    source.ready(json!({"covered":"scope"})).unwrap();
    source.report_gap("gap", json!({"lost":12})).unwrap();
    let mut definition = source.definition().unwrap();
    definition.id = "source-two".into();
    let source_two = project.register_source(&run, definition).unwrap();
    let first_sources = project.sources(&run, limits, None).unwrap();
    let source_cursor = first_sources.continuation.unwrap();
    source_two.close(json!({"complete":false})).unwrap();
    source_two.report_gap("closed", json!({})).unwrap_err();
    let second_old = project.sources(&run, limits, Some(&source_cursor)).unwrap();
    assert!(!second_old.items[0].closed);
    assert!(second_old.items[0].cutoff.is_none());
    let all = project.sources(&run, QueryLimits::default(), None).unwrap();
    assert_eq!(all.items[0].gap_count, 1);
    assert!(all.items[0].ready);
    assert!(all.items[1].closed);
    let events = project
        .source_events(&run, "source", QueryLimits::default(), None)
        .unwrap();
    assert_eq!(events.items.len(), 2);
    assert_eq!(events.items[1].metadata.value.as_ref().unwrap()["lost"], 12);
    drop(source_two);
    drop(source);
    drop(project);
    let reopened = Project::open(dir.path(), "p").unwrap();
    let investigations = reopened
        .investigations(QueryLimits::default(), None)
        .unwrap();
    assert_eq!(investigations.items.len(), 3);
    let runs = reopened
        .runs(
            &investigations.items[0].reference,
            QueryLimits::default(),
            None,
        )
        .unwrap();
    let sources = reopened
        .sources(&runs.items[0].reference, QueryLimits::default(), None)
        .unwrap();
    let schema = &sources.items[0].definition.value.as_ref().unwrap().schemas[0];
    assert!(schema.fields["count"].kind.supports_equality());
    assert_eq!(schema.fields["count"].unit.as_deref(), Some("items"));
    assert_eq!(
        reopened
            .source_events(&run, "source", QueryLimits::default(), None)
            .unwrap()
            .items[1]
            .kind,
        "gap"
    );
    let foreign = Project::create(dir.path(), "foreign").unwrap();
    assert!(matches!(
        foreign.investigations(limits, Some(&cursor)),
        Err(Error::ForeignProject)
    ));
}

#[test]
fn targets_include_borrowed_instances_without_sources_and_preserve_the_first_view() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let (run, _) = prepared_source(&p);
    let large = json!({"instance":"a".repeat(9000)});
    let target = p
        .register_target(&run, "borrowed", large.clone(), false)
        .unwrap();
    let limits = QueryLimits {
        max_rows: 1,
        max_bytes: 2048,
    };
    let reader = Project::open_read_only(dir.path(), &p.binding()).unwrap();
    let first = reader.targets(&run, limits, None).unwrap();
    let cursor = first.continuation.unwrap();
    assert!(first.items[0].owned);
    assert_eq!(first.items[0].identity.value.as_ref().unwrap()["pid"], 42);
    p.register_target(&run, "late", json!({}), true).unwrap();
    let next = reader.targets(&run, limits, Some(&cursor)).unwrap();
    assert!(next.continuation.is_none());
    assert_eq!(next.revision, first.revision);
    let b = &next.items[0];
    assert_eq!(b.reference, target);
    assert!(!b.owned);
    assert!(b.identity.value.is_none());
    let data = reader.read_value(&b.identity.reference, 0, 16000).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&data.bytes).unwrap(),
        large
    );
    assert!(reader.requests(&run, limits, Some(&cursor)).is_err());
    assert_eq!(
        reader
            .targets(&run, Default::default(), None)
            .unwrap()
            .items
            .len(),
        3
    );
}
