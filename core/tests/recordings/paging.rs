use super::record;
use crate::fixtures::prepared_source;
use hunin_core::project::{Error, Project};
use hunin_core::query::{Context, FieldFilter, Origin, Query, QueryLimits, TimeFilter};
use hunin_core::records::Record;
use serde_json::json;

#[test]
fn keyset_views_filter_exact_fields_and_do_not_mix_new_records() {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let (run, source) = prepared_source(&project);
    let records: Vec<_> = (0..11).map(|n| record(&format!("item-{n}"), n)).collect();
    source.append(&records).unwrap();
    let mut query = Query::new(run.clone());
    query.function = Some("preparePreview".into());
    query.time = Some(TimeFilter {
        clock: "clock-a".into(),
        start: 12,
        end: 15,
    });
    let limits = QueryLimits {
        max_rows: 3,
        max_bytes: 8192,
    };
    let first = project.query(&query, limits, None).unwrap();
    let revision = first.revision;
    source.append(&[record("arrived-later", 99)]).unwrap();
    project
        .add_context(
            &run,
            Context {
                id: "label".into(),
                subject: "preview".into(),
                origin: Origin::Contributed,
                value: json!({"asset":"a.png"}),
                corrects: None,
            },
        )
        .unwrap();
    let mut all = first.records;
    let mut cursor = first.continuation;
    while let Some(token) = cursor {
        let page = project.query(&query, limits, Some(&token)).unwrap();
        assert_eq!(page.revision, revision);
        all.extend(page.records);
        cursor = page.continuation;
    }
    assert_eq!(all.len(), 11);
    assert!(
        all.iter()
            .all(|entry| entry.reference.id != "arrived-later")
    );
    let mut filtered = Query::new(run);
    filtered.fields.push(FieldFilter {
        name: "count".into(),
        value: json!(7),
    });
    assert_eq!(
        project
            .query(&filtered, QueryLimits::default(), None)
            .unwrap()
            .records[0]
            .reference
            .id,
        "item-7"
    );
    let token = project
        .query(&query, limits, None)
        .unwrap()
        .continuation
        .unwrap();
    let mut changed = query.clone();
    changed.function = Some("another".into());
    assert!(matches!(
        project.query(&changed, limits, Some(&token)),
        Err(Error::Conflict(_))
    ));
    let other = Project::create(dir.path(), "other").unwrap();
    let (other_run, _) = prepared_source(&other);
    assert!(matches!(
        other.query(&Query::new(other_run), limits, Some(&token)),
        Err(Error::ForeignProject)
    ));
}

#[test]
fn large_records_use_bounded_references_and_incremental_value_reads() {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let (run, source) = prepared_source(&project);
    let mut large = record("large", 8);
    large.payload["detail"] = json!("🌒".repeat(180000));
    source.append(std::slice::from_ref(&large)).unwrap();
    let page = project
        .query(
            &Query::new(run),
            QueryLimits {
                max_rows: 10,
                max_bytes: 2048,
            },
            None,
        )
        .unwrap();
    assert!(serde_json::to_vec(&page).unwrap().len() <= 2048);
    assert!(page.records[0].record.is_none());
    let reference = &page.records[0].value;
    let mut bytes = Vec::new();
    let mut offset = 0;
    loop {
        let chunk = project.read_value(reference, offset, 65537).unwrap();
        assert!(chunk.bytes.len() <= 65537);
        bytes.extend(chunk.bytes);
        if let Some(next) = chunk.next_offset {
            offset = next;
        } else {
            break;
        }
    }
    assert_eq!(serde_json::from_slice::<Record>(&bytes).unwrap(), large);
    assert!(matches!(
        project.read_value(reference, reference.bytes + 1, 1),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn equal_source_local_clock_names_cannot_imply_cross_source_alignment() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let (run, source) = prepared_source(&project);
    let mut definition = source.definition().unwrap();
    definition.id = "another".into();
    let another = project.register_source(&run, definition).unwrap();
    source.append(&[record("first", 1)]).unwrap();
    another.append(&[record("second", 2)]).unwrap();
    let mut query = Query::new(run);
    query.time = Some(TimeFilter {
        clock: "clock-a".into(),
        start: 10,
        end: 20,
    });
    assert!(matches!(
        project.query(&query, QueryLimits::default(), None),
        Err(Error::Invalid(_))
    ));
    query.source = Some("source".into());
    assert_eq!(
        project
            .query(&query, QueryLimits::default(), None)
            .unwrap()
            .records[0]
            .reference
            .id,
        "first"
    );
    query.time.as_mut().unwrap().clock = "unknown".into();
    assert!(matches!(
        project.query(&query, QueryLimits::default(), None),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn record_continuations_pin_the_schema_version_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let (run, source) = prepared_source(&project);
    let view = source
        .append(&[record("a", 1), record("b", 2)])
        .unwrap()
        .revision;
    let mut query = Query::new(run);
    query.source = Some(source.id().into());
    query.schema = Some("measure".into());
    let limits = QueryLimits {
        max_rows: 1,
        ..QueryLimits::default()
    };
    let page = project
        .query_at(&query, limits, view, Some(1), None)
        .unwrap();
    let saved = serde_json::to_vec(&page.continuation.unwrap()).unwrap();
    drop(source);
    drop(project);
    let project = Project::open(dir.path(), "p").unwrap();
    let token = serde_json::from_slice(&saved).unwrap();
    let next = project
        .query_at(&query, limits, view, Some(1), Some(&token))
        .unwrap();
    assert_eq!(next.records[0].reference.id, "b");
    for version in [None, Some(2)] {
        assert!(matches!(
            project.query_at(&query, limits, view, version, Some(&token)),
            Err(Error::Conflict(_))
        ));
    }
    assert!(matches!(
        project.query(&query, limits, Some(&token)),
        Err(Error::Conflict(_))
    ));
}

#[test]
fn rotated_store_rejects_record_context_and_relationship_continuations() {
    use hunin_core::query::{Direction, Relationship};

    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let (run, source) = prepared_source(&project);
    source
        .append(&[record("root", 0), record("a", 1), record("b", 2)])
        .unwrap();
    let root = source.record_ref("root");
    for id in ["a", "b"] {
        project
            .add_context(
                &run,
                Context {
                    id: id.into(),
                    subject: "root".into(),
                    origin: Origin::Contributed,
                    value: json!({}),
                    corrects: None,
                },
            )
            .unwrap();
        project
            .add_relationship(
                &run,
                Relationship {
                    id: id.into(),
                    from: root.clone(),
                    to: source.record_ref(id),
                    kind: "causes".into(),
                    origin: Origin::Instrumented,
                    corrects: None,
                    metadata: json!({}),
                },
            )
            .unwrap();
    }
    let query = Query::new(run.clone());
    let limits = QueryLimits {
        max_rows: 1,
        ..QueryLimits::default()
    };
    let direction = Direction::Forward;
    let records = project
        .query(&query, limits, None)
        .unwrap()
        .continuation
        .unwrap();
    let contexts = project
        .contexts(&run, None, limits, None)
        .unwrap()
        .continuation
        .unwrap();
    let edges = project
        .relationships(&root, direction, None, limits, None)
        .unwrap()
        .continuation
        .unwrap();
    drop(source);
    project.invalidate_bindings().unwrap();
    let reopened = Project::open(dir.path(), "p").unwrap();
    assert!(matches!(
        reopened.query(&query, limits, Some(&records)),
        Err(Error::ForeignProject)
    ));
    assert!(matches!(
        reopened.contexts(&run, None, limits, Some(&contexts)),
        Err(Error::ForeignProject)
    ));
    assert!(matches!(
        reopened.relationships(&root, direction, None, limits, Some(&edges)),
        Err(Error::ForeignProject)
    ));
}
