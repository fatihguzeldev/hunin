use super::record;
use crate::fixtures::prepared_source;
use hunin_core::project::{Error, Project};
use hunin_core::query::{Context, Direction, Origin, QueryLimits, Relationship};
use serde_json::{Value, json};

#[test]
fn context_corrections_and_handoff_links_preserve_old_views() {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let (run, source) = prepared_source(&project);
    source
        .append(&[
            record("operation", 1),
            record("work", 2),
            record("unrelated", 3),
        ])
        .unwrap();
    source.close(json!({"complete":true})).unwrap();
    project
        .add_context(
            &run,
            Context {
                id: "a".into(),
                subject: "operation".into(),
                origin: Origin::Contributed,
                value: json!({"asset":"old.png"}),
                corrects: None,
            },
        )
        .unwrap();
    let old = project.revision().unwrap();
    project
        .add_context(
            &run,
            Context {
                id: "b".into(),
                subject: "operation".into(),
                origin: Origin::Contributed,
                value: json!({"asset":"new.png"}),
                corrects: Some("a".into()),
            },
        )
        .unwrap();
    assert_eq!(
        project
            .contexts(&run, Some(old), QueryLimits::default(), None)
            .unwrap()
            .contexts[0]
            .context
            .as_ref()
            .unwrap()
            .id,
        "a"
    );
    assert_eq!(
        project
            .contexts(&run, None, QueryLimits::default(), None)
            .unwrap()
            .contexts[0]
            .context
            .as_ref()
            .unwrap()
            .id,
        "b"
    );
    let operation = source.record_ref("operation");
    let work = source.record_ref("work");
    let link = Relationship {
        id: "handoff".into(),
        from: operation.clone(),
        to: work.clone(),
        kind: "causes".into(),
        origin: Origin::Instrumented,
        corrects: None,
        metadata: json!({"thread":"worker"}),
    };
    project.add_relationship(&run, link.clone()).unwrap();
    for (endpoint, direction) in [
        (&operation, Direction::Forward),
        (&work, Direction::Reverse),
    ] {
        let page = project
            .relationships(endpoint, direction, None, QueryLimits::default(), None)
            .unwrap();
        assert_eq!(page.relationships.len(), 1);
        assert!(page.relationships[0].from_present && page.relationships[0].to_present);
        assert_eq!(page.relationships[0].relationship.as_ref().unwrap(), &link);
    }
    assert!(
        project
            .relationships(
                &source.record_ref("unrelated"),
                Direction::Forward,
                None,
                QueryLimits::default(),
                None
            )
            .unwrap()
            .relationships
            .is_empty()
    );
    let reverse = Relationship {
        id: "cycle".into(),
        from: work,
        to: operation,
        kind: "causes".into(),
        origin: Origin::Captured,
        corrects: None,
        metadata: Value::Null,
    };
    assert!(matches!(
        project.add_relationship(&run, reverse),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn a_rejected_causal_batch_keeps_no_prefix_or_revision() {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let (run, source) = prepared_source(&project);
    let from = source.record_ref("unresolved-a");
    let to = source.record_ref("unresolved-b");
    let before = project.revision().unwrap();
    let a = Relationship {
        id: "a".into(),
        from: from.clone(),
        to: to.clone(),
        kind: "causes".into(),
        origin: Origin::Contributed,
        corrects: None,
        metadata: Value::Null,
    };
    let b = Relationship {
        id: "b".into(),
        from: to,
        to: from.clone(),
        ..a.clone()
    };
    assert!(matches!(
        project.add_relationships(&run, &[a, b]),
        Err(Error::Invalid(_))
    ));
    assert_eq!(project.revision().unwrap(), before);
    assert!(
        project
            .relationships(
                &from,
                Direction::Forward,
                None,
                QueryLimits::default(),
                None
            )
            .unwrap()
            .relationships
            .is_empty()
    );
}
