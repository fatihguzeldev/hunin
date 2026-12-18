use super::record;
use crate::fixtures::prepared_source;
use hunin_core::project::{Error, Project};
use hunin_core::query::{FieldFilter, Query, QueryLimits};
use hunin_core::records::{FieldSchema, FieldType};
use serde_json::{Value, json};

#[test]
fn small_profiler_durations_keep_their_exact_float_bits_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let (_, source) = prepared_source(&project);
    let mut expected = record("duration", 1);
    let seconds = 2.0076461125511958e-7_f64;
    expected.payload["seconds"] = json!(seconds);
    let reference = source.record_ref("duration");
    source
        .append_batch("duration", std::slice::from_ref(&expected))
        .unwrap();
    drop(source);
    drop(project);
    let reopened = Project::open(directory.path(), "p").unwrap();
    let actual = reopened.record(&reference, None).unwrap();
    assert_eq!(
        actual.payload["seconds"].as_f64().unwrap().to_bits(),
        seconds.to_bits()
    );
    assert_eq!(actual, expected);
}

#[test]
fn signed_zero_field_predicates_cannot_switch_a_continuation_to_another_set() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let (run, original) = prepared_source(&project);
    let mut definition = original.definition().unwrap();
    definition.id = "floats".into();
    definition.schemas[0].fields.insert(
        "seconds".into(),
        FieldSchema {
            kind: FieldType::Float,
            required: true,
            unit: Some("seconds".into()),
            meaning: "exact source scalar".into(),
        },
    );
    let source = project.register_source(&run, definition).unwrap();
    for (id, seconds) in [
        ("negative-one", -0.0),
        ("negative-two", -0.0),
        ("positive-one", 0.0),
        ("positive-two", 0.0),
    ] {
        let mut value = record(id, 1);
        value.payload["seconds"] = json!(seconds);
        source.append(&[value]).unwrap();
    }
    let mut query = Query::new(run);
    query.source = Some("floats".into());
    query.fields.push(FieldFilter {
        name: "seconds".into(),
        value: json!(-0.0),
    });
    let limits = QueryLimits {
        max_rows: 1,
        max_bytes: 2048,
    };
    let first = project.query(&query, limits, None).unwrap();
    assert_eq!(first.records[0].reference.id, "negative-one");
    let cursor = first.continuation.as_ref().unwrap();
    let mut changed = query.clone();
    changed.fields[0].value = json!(0.0);
    let positive = project.query(&changed, limits, None).unwrap();
    assert_eq!(positive.records[0].reference.id, "positive-one");
    assert!(matches!(
        project.query(&changed, limits, Some(cursor)),
        Err(Error::Conflict(_))
    ));
    let second = project.query(&query, limits, Some(cursor)).unwrap();
    assert_eq!(second.records[0].reference.id, "negative-two");
    assert!(second.continuation.is_none());
}

#[test]
fn nullable_fields_are_declared_and_unsupported_predicates_are_explicit() {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let (run, source) = prepared_source(&project);
    let mut definition = source.definition().unwrap();
    definition.id = "nullable".into();
    definition.schemas[0].fields.insert(
        "file".into(),
        FieldSchema {
            kind: FieldType::Nullable(Box::new(FieldType::String)),
            required: true,
            unit: None,
            meaning: "builtin has no source file".into(),
        },
    );
    definition.schemas[0].fields.insert(
        "children".into(),
        FieldSchema {
            kind: FieldType::Array,
            required: false,
            unit: None,
            meaning: "retained child references".into(),
        },
    );
    let source = project.register_source(&run, definition).unwrap();
    let mut value = record("builtin", 1);
    value.payload["file"] = Value::Null;
    value.payload["children"] = json!([1, 2]);
    source.append(&[value.clone()]).unwrap();
    let mut query = Query::new(run);
    query.source = Some("nullable".into());
    query.fields = vec![FieldFilter {
        name: "file".into(),
        value: Value::Null,
    }];
    assert_eq!(
        project
            .query(&query, QueryLimits::default(), None)
            .unwrap()
            .records
            .len(),
        1
    );
    for (name, value) in [
        ("unknown", json!(1)),
        ("extra", json!({"preserved":true})),
        ("children", json!([1, 2])),
        ("count", json!("one")),
    ] {
        query.fields = vec![FieldFilter {
            name: name.into(),
            value,
        }];
        assert!(matches!(
            project.query(&query, QueryLimits::default(), None),
            Err(Error::Invalid(_))
        ));
    }
    value.id = "missing".into();
    value.payload.as_object_mut().unwrap().remove("file");
    assert!(matches!(source.append(&[value]), Err(Error::Invalid(_))));
}

#[test]
fn field_intersection_preserves_dimension_time_and_version_filters() {
    use hunin_core::query::TimeFilter;

    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let (run, original) = prepared_source(&project);
    let mut definition = original.definition().unwrap();
    definition.id = "multiple".into();
    definition.schemas[0].fields.insert(
        "cached".into(),
        FieldSchema {
            kind: FieldType::Boolean,
            required: true,
            unit: None,
            meaning: "cache hit".into(),
        },
    );
    let mut second = definition.schemas[0].clone();
    second.version = 2;
    definition.schemas.push(second);
    let source = project.register_source(&run, definition).unwrap();
    let make = |id, count, cached| {
        let mut value = record(id, count);
        value.payload["cached"] = json!(cached);
        value
    };
    let mut other_version = make("other-version", 7, true);
    other_version.schema_version = 2;
    let mut other_time = make("other-time", 7, true);
    other_time.time.as_mut().unwrap().end = Some(11);
    let mut other_function = make("other-function", 7, true);
    other_function.function = None;
    let rows = [
        make("match", 7, true),
        make("miss", 7, false),
        make("count", 8, true),
        other_version,
        other_time,
        other_function,
    ];
    let view = source.append(&rows).unwrap().revision;
    let mut query = Query::new(run);
    query.schema = Some("measure".into());
    query.source = Some(source.id().into());
    query.function = Some("preparePreview".into());
    query.time = Some(TimeFilter {
        clock: "clock-a".into(),
        start: 12,
        end: 15,
    });
    query.fields = vec![
        FieldFilter {
            name: "count".into(),
            value: json!(7),
        },
        FieldFilter {
            name: "cached".into(),
            value: json!(true),
        },
    ];
    let page = project
        .query_at(&query, QueryLimits::default(), view, Some(1), None)
        .unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].reference.id, "match");
}
