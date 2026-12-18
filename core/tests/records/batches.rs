use hunin_core::project::Project;
use hunin_core::records::{
    Clock, FieldSchema, FieldType, Record, RecordSchema, RecordTime, SourceDefinition,
};
use serde_json::json;
use std::collections::BTreeMap;

fn definition() -> SourceDefinition {
    SourceDefinition {
        id: "producer".into(),
        target: None,
        schemas: vec![RecordSchema {
            name: "counts".into(),
            version: 1,
            description: "source-specific exact counter".into(),
            fields: BTreeMap::from([(
                "count".into(),
                FieldSchema {
                    kind: FieldType::Unsigned,
                    required: true,
                    unit: Some("events".into()),
                    meaning: "observed completed events".into(),
                },
            )]),
        }],
        clocks: vec![Clock {
            id: "producer-clock".into(),
            ticks_per_second: 1_000_000,
            description: "source monotonic microseconds, not core arrival time".into(),
        }],
        interpretation: "counter-v1".into(),
        metadata: json!({"method":"instrumented call counter","coverage":"prepared operation"}),
    }
}

fn record(id: &str, count: u64) -> Record {
    Record {
        id: id.into(),
        schema: "counts".into(),
        schema_version: 1,
        subject: "worker-1".into(),
        time: Some(RecordTime {
            clock: "producer-clock".into(),
            start: 100,
            end: Some(110),
            uncertainty: 3,
        }),
        function: None,
        location: None,
        operation: Some("asset-1".into()),
        payload: json!({"count":count,"unknown_optional":{"label":"preserve me"}}),
    }
}

fn setup(
    root: &std::path::Path,
) -> (
    Project,
    hunin_core::project::Reference,
    hunin_core::records::SourceHandle,
) {
    let p = Project::create(root, "p").unwrap();
    let i = p.create_investigation("i", "delivery", json!({})).unwrap();
    let r = p.create_run(&i, "r", json!({})).unwrap();
    let s = p.register_source(&r, definition()).unwrap();
    (p, r, s)
}

#[test]
fn malformed_and_conflicting_batches_publish_nothing() {
    let root = tempfile::tempdir().unwrap();
    let (_p, _r, s) = setup(root.path());
    let first = record("first", 7);
    let mut invalid = record("invalid", 9);
    invalid.payload = json!({"count":"not an integer"});
    assert!(
        s.append_batch("invalid", &[first.clone(), invalid])
            .is_err()
    );
    assert_eq!(
        s.append_batch("valid", std::slice::from_ref(&first))
            .unwrap()
            .inserted,
        1
    );
    let new = record("new", 7);
    let conflict = record("first", 99);
    assert!(
        s.append_batch("conflict", &[new.clone(), conflict])
            .is_err()
    );
    assert_eq!(s.append(std::slice::from_ref(&new)).unwrap().inserted, 1);
    assert_eq!(s.append(std::slice::from_ref(&new)).unwrap().replayed, 1);
    assert_eq!(
        s.append(&[record("equal-payload-new-identity", 7)])
            .unwrap()
            .inserted,
        1
    );
}

#[test]
fn reopen_preserves_meaning_and_closed_cutoff_but_resolves_known_replay() {
    let root = tempfile::tempdir().unwrap();
    let (p, r, s) = setup(root.path());
    let expected = record("first", u64::MAX);
    let outcome = s
        .append_batch("delivery", std::slice::from_ref(&expected))
        .unwrap();
    s.report_gap(
        "gap-1",
        json!({"lost_count":null,"reason":"unknown interval"}),
    )
    .unwrap();
    let cutoff = s
        .close(json!({"complete":false,"reason":"interrupted"}))
        .unwrap();
    assert!(cutoff >= outcome.revision);
    drop(s);
    drop(p);
    let p = Project::open(root.path(), "p").unwrap();
    let s = p.source(&r, "producer").unwrap();
    assert_eq!(s.definition().unwrap(), definition());
    assert_eq!(s.append_batch("delivery", &[expected]).unwrap().replayed, 1);
    assert!(s.append(&[record("late", 1)]).is_err());
    assert!(s.ready(json!({"late":true})).is_err());
    assert!(s.report_gap("late-gap", json!({})).is_err());
    assert!(s.status().unwrap().closed);
}

#[test]
fn target_reference_from_another_run_cannot_rebind_equal_local_ids() {
    let root = tempfile::tempdir().unwrap();
    let (p, r, _s) = setup(root.path());
    let i = p.reference("i");
    let other = p.create_run(&i, "other", json!({})).unwrap();
    let a = p
        .register_target(&r, "same-pid-label", json!({"start":1}), false)
        .unwrap();
    p.register_target(&other, "same-pid-label", json!({"start":2}), false)
        .unwrap();
    let mut source = definition();
    source.id = "foreign-target".into();
    source.target = Some(a);
    assert!(p.register_source(&other, source).is_err());
}

#[test]
fn unsupported_clock_and_schema_do_not_become_valid_by_arrival() {
    let root = tempfile::tempdir().unwrap();
    let (_p, _r, s) = setup(root.path());
    let mut bad = record("wrong-clock", 1);
    bad.time.as_mut().unwrap().clock = "another-clock".into();
    assert!(s.append(&[bad]).is_err());
    let mut bad = record("wrong-schema", 1);
    bad.schema_version = 2;
    assert!(s.append(&[bad]).is_err());
    assert_eq!(s.append(&[record("valid", 1)]).unwrap().inserted, 1);
}

#[test]
fn nested_contracts_normalize_validate_and_serialize_singletons() {
    use hunin_core::records::CustomSchemas;
    let schemas=CustomSchemas::parse(&json!({"summary":{"data":[[{"n":{"$type":"integer","optional":false},"ok":{"$type":"boolean","nullable":true}}]],"extra":{"$type":"float","optional":true}}})).unwrap();
    assert_eq!(
        schemas.declarations(),
        json!({"summary":{"data":[[{"n":"signed","ok":{"$type":"boolean","nullable":true}}]],"extra":{"$type":"float","optional":true}}})
    );
    let schema = schemas.get("summary").unwrap();
    let payload = json!({"data":[[{"n":1,"ok":null}],[]]});
    schema.validate("summary", 0, &payload).unwrap();
    for bad in [
        json!({"data":[[{"n":1}]]}),
        json!({"data":[[{"n":1,"ok":"true"}]]}),
        json!({"data":[[],[{"n":1,"ok":true,"unknown":3}]]}),
        json!({"data":[],"extra":9007199254740993_u64}),
    ] {
        assert!(schema.validate("summary", 0, &bad).is_err());
    }
    for bad in [
        json!({"summary":{"x":{"$type":"string","unit":"s"}}}),
        json!({"sdk.event":{"n":"signed"}}),
        json!({"summary":{"x":[{"$type":"string","optional":false}]}}),
        json!({"summary":{"x":[[[[[[[["boolean"]]]]]]]]}}),
    ] {
        assert!(CustomSchemas::parse(&bad).is_err());
    }
    let root = tempfile::tempdir().unwrap();
    let (project, run, _) = setup(root.path());
    let mut definition = definition().with_custom_schemas(schemas.clone()).unwrap();
    definition.id = "custom".into();
    let mut tampered = definition.clone();
    tampered.schemas.last_mut().unwrap().version = 2;
    assert!(project.register_source(&run, tampered).is_err());
    let source = project.register_source(&run, definition).unwrap();
    assert_eq!(
        source.definition().unwrap().custom_schemas().unwrap(),
        schemas
    );
    let mut first = record("first", 0);
    first.schema = "summary".into();
    first.payload = payload;
    let mut second = first.clone();
    second.id = "second".into();
    let mut invalid = second.clone();
    invalid.payload = json!({"data":[[],[{"n":1,"ok":0}]]});
    let error = source
        .append_batch("invalid", &[first.clone(), invalid])
        .unwrap_err();
    assert!(
        error.to_string().contains("summary[1].data[1][0].ok"),
        "{error}"
    );
    std::thread::scope(|scope| {
        let a = scope.spawn(|| source.append_batch("a", std::slice::from_ref(&first)));
        let b = source.append_batch("b", std::slice::from_ref(&second));
        assert_ne!(a.join().unwrap().is_ok(), b.is_ok());
    });
}

#[test]
fn descriptor_option_names_are_ordinary_object_fields() {
    use hunin_core::records::CustomSchemas;
    let map=CustomSchemas::parse(&json!({"item":{"entry":{"unit":"string","nullable":"boolean","optional":"boolean","meaning":"string"}}})).unwrap();
    let c = map.get("item").unwrap();
    let projection = c.projection("item");
    let field = &projection.fields["entry"];
    assert!(field.required);
    assert_eq!(field.kind, FieldType::Object);
    assert_eq!(field.meaning, "entry");
    assert_eq!(field.unit, None);
    for payload in [json!({}), json!({"entry":null})] {
        assert!(c.validate("item", 0, &payload).is_err());
    }
    c.validate(
        "item",
        0,
        &json!({"entry":{"unit":"count","nullable":true,"optional":false,"meaning":"counter"}}),
    )
    .unwrap();
}

#[test]
fn new_receipts_have_their_own_publication_boundary_even_without_new_records() {
    use hunin_core::project::Error;

    let root = tempfile::tempdir().unwrap();
    let (project, run, source) = setup(root.path());
    let records = [record("a", 1), record("b", 2)];
    source.append(&records).unwrap();
    for (delivery, batch) in [("empty", &records[..0]), ("reused", &records[..])] {
        let before = project.revision().unwrap();
        let receipt = source.append_batch(delivery, batch).unwrap();
        assert_eq!(receipt.inserted, 0);
        assert_eq!(receipt.replayed, batch.len());
        assert!(matches!(
            project.delivery(&run, source.id(), delivery, before),
            Err(Error::NotFound(_))
        ));
        assert_eq!(receipt.revision, before + 1);
        let visible = project
            .delivery(&run, source.id(), delivery, receipt.revision)
            .unwrap();
        assert_eq!(visible["records"], batch.len());
        assert_eq!(source.append_batch(delivery, batch).unwrap(), receipt);
        assert_eq!(project.revision().unwrap(), receipt.revision);
    }
    let mut reversed = records;
    reversed.reverse();
    assert!(matches!(
        source.append_batch("reused", &reversed),
        Err(Error::Conflict(_))
    ));
}
