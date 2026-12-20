use crate::source::{prepared_source, record};
use hunin_core::project::{Error, Project};
use hunin_core::query::{Query, QueryLimits};
use serde_json::json;

#[test]
fn discard_only_the_reviewed_seal_of_a_completed_import_after_an_interruption() {
    use hunin_core::{
        control::{Controller, RunIntent},
        records::Spool,
    };
    use std::fs;

    for complete in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let project = Project::create(root, "demo").unwrap();
        let binding = project.binding();
        let (run, source) = prepared_source(&project);
        let controller = Controller::new(project.clone());
        let launch = controller
            .submit_known(
                &Project::new_id().unwrap(),
                RunIntent::Launch {
                    run: run.clone(),
                    arguments: json!({}),
                },
            )
            .unwrap()
            .outcome;
        controller.dispatch(&launch.request).unwrap();
        source.ready(json!({})).unwrap();
        let row = record("one", 1);
        let mut spool = Spool::new(&project.directory().join("tmp")).unwrap();
        spool.push(&row).unwrap();
        let seal = spool.seal(&source).unwrap();
        if complete {
            source.append_batch("extraction-0", &[row]).unwrap();
        }
        source
            .close(json!({"profile_import_complete":complete}))
            .unwrap();
        // the owner exits between source closure and removing the staging file.
        drop((spool, source, controller, project));

        let reopened = Project::open_bound(root, &binding).unwrap();
        assert!(seal.available(&reopened).unwrap());
        Controller::new(reopened.clone())
            .reconcile(&launch.request, json!({"owner":"gone"}), true)
            .unwrap();
        let report = reopened.storage_report().unwrap();
        assert_eq!(report.unresolved, 0);
        let area = &report.scratch[0];
        let path = reopened.directory().join("tmp").join(&area.name);
        drop(reopened);
        let discard = || Project::discard_scratch(root, &binding, report.revision, area);
        assert!(Project::retire(root, &binding, report.revision).is_err());
        if !complete {
            assert!(discard().is_err());
            assert!(path.exists());
            continue;
        }
        let original = fs::read(&path).unwrap();
        fs::write(&path, vec![0; original.len()]).unwrap();
        assert!(discard().is_err());
        assert!(path.exists());
        fs::write(&path, original).unwrap();
        discard().unwrap();
        assert!(!path.exists());
        let reopened = Project::open_read_only(root, &binding).unwrap();
        let retained = reopened.source(&run, "source").unwrap();
        assert_eq!(retained.published_profile_rows(report.revision).unwrap(), 1);
        drop((retained, reopened));
        Project::retire(root, &binding, report.revision).unwrap();
    }
}

#[test]
fn project_binding_source_lifetimes_and_exact_values_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let a = Project::create(dir.path(), "a").unwrap();
    let b = Project::create(dir.path(), "b").unwrap();
    a.set_metadata(json!({"repository":"same/path"})).unwrap();
    b.set_metadata(json!({"repository":"same/path"})).unwrap();
    let (run_a, source_a) = prepared_source(&a);
    let (run_b, source_b) = prepared_source(&b);
    let first = record("same-id", u64::MAX);
    let second = record("same-id", 17);
    source_a
        .append_batch("same-delivery", std::slice::from_ref(&first))
        .unwrap();
    source_b
        .append_batch("same-delivery", std::slice::from_ref(&second))
        .unwrap();
    let reference = source_a.record_ref("same-id");
    assert!(matches!(
        b.record(&reference, None),
        Err(Error::ForeignProject)
    ));
    let query_a = Query::new(run_a.clone());
    let first_page = a
        .query(
            &query_a,
            QueryLimits {
                max_rows: 1,
                max_bytes: 2048,
            },
            None,
        )
        .unwrap();
    assert_eq!(
        first_page.records[0].record.as_ref().unwrap().payload["count"],
        json!(u64::MAX)
    );
    let old_definition = source_a.definition().unwrap();
    let other_run = a
        .create_run(&a.reference("investigation"), "other-run", json!({}))
        .unwrap();
    a.register_target(
        &other_run,
        "target",
        json!({"pid":42,"start":"instance-b"}),
        true,
    )
    .unwrap();
    assert!(matches!(
        a.register_source(&other_run, old_definition),
        Err(Error::Conflict(_))
    ));
    a.set_metadata(json!({"repository":"moved/path"})).unwrap();
    drop(source_a);
    drop(a);
    let reopened = Project::open(dir.path(), "a").unwrap();
    assert_eq!(reopened.metadata().unwrap()["repository"], "moved/path");
    assert_eq!(reopened.record(&reference, None).unwrap(), first);
    assert_eq!(
        b.query(&Query::new(run_b), QueryLimits::default(), None)
            .unwrap()
            .records[0]
            .record
            .as_ref()
            .unwrap(),
        &second
    );
}

#[test]
fn replay_conflict_and_invalid_batches_are_atomic_and_fenced() {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let (run, source) = prepared_source(&project);
    source
        .ready(json!({"coverage":"ready-before-work"}))
        .unwrap();
    let accepted = source
        .append_batch("batch", &[record("one", 1), record("two", 1)])
        .unwrap();
    assert_eq!((accepted.inserted, accepted.replayed), (2, 0));
    let revision = project.revision().unwrap();
    let replay = source
        .append_batch("batch", &[record("one", 1), record("two", 1)])
        .unwrap();
    assert_eq!((replay.inserted, replay.replayed), (0, 2));
    assert_eq!(project.revision().unwrap(), revision);
    assert!(matches!(
        source.append_batch("batch", &[record("one", 9)]),
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        source.append(&[record("three", 3), record("one", 9)]),
        Err(Error::Conflict(_))
    ));
    let mut wrong = record("invalid", 5);
    wrong.payload = json!({"count":"five"});
    assert!(matches!(
        source.append(&[record("four", 4), wrong]),
        Err(Error::Invalid(_))
    ));
    source
        .report_gap("gap-1", json!({"lost":null,"reason":"unknown tail"}))
        .unwrap();
    source.close(json!({"complete":false})).unwrap();
    assert!(matches!(
        source.append_batch("late-empty", &[]),
        Err(Error::Closed)
    ));
    assert!(matches!(
        source.append_batch("late-receipt", &[record("one", 1)]),
        Err(Error::Closed)
    ));
    assert_eq!(source.append(&[record("one", 1)]).unwrap().replayed, 1);
    assert!(matches!(
        source.append(&[record("late", 8)]),
        Err(Error::Closed)
    ));
    assert!(matches!(source.ready(json!({})), Err(Error::Closed)));
    assert!(source.status().unwrap().closed);
    let page = project
        .query(&Query::new(run), QueryLimits::default(), None)
        .unwrap();
    assert_eq!(page.records.len(), 2);
    drop(source);
    drop(project);
    let project = Project::open(dir.path(), "p").unwrap();
    let reopened = project.source(&project.reference("run"), "source").unwrap();
    assert_eq!(
        reopened
            .append_batch("batch", &[record("one", 1), record("two", 1)])
            .unwrap()
            .replayed,
        2
    );
    assert!(matches!(
        reopened.append(&[record("late", 8)]),
        Err(Error::Closed)
    ));
}
