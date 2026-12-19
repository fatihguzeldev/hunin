use hunin_core::{
    control::{Controller, RunIntent},
    project::{Error, Project},
    query::QueryLimits,
};
use serde_json::json;

const ONE: QueryLimits = QueryLimits {
    max_rows: 1,
    max_bytes: 2048,
};

#[test]
fn project_history_pins_membership_and_keeps_large_conditions_addressable() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::create(root.path(), "p").unwrap();
    let a = project
        .create_investigation("a", "export", json!({}))
        .unwrap();
    let b = project
        .create_investigation("b", "render", json!({}))
        .unwrap();
    let first = project
        .create_run(&a, "one", json!({"input":"image"}))
        .unwrap();
    let conditions = json!({"input":"image".repeat(2000)});
    let second = project.create_run(&b, "two", conditions.clone()).unwrap();
    let page = project.all_runs(ONE, None).unwrap();
    assert_eq!(page.items[0].reference, first);
    assert_eq!(page.items[0].investigation, a);
    assert_eq!(
        page.items[0].conditions.value.as_ref().unwrap()["input"],
        "image"
    );
    let cursor = serde_json::to_vec(&page.continuation.unwrap()).unwrap();
    project.create_run(&a, "later", json!(null)).unwrap();
    drop(project);

    let project = Project::open(root.path(), "p").unwrap();
    let cursor = serde_json::from_slice(&cursor).unwrap();
    let last = project.all_runs(ONE, Some(&cursor)).unwrap();
    assert_eq!(last.revision, page.revision);
    assert!(last.continuation.is_none());
    assert!(serde_json::to_vec(&last).unwrap().len() <= ONE.max_bytes);
    assert_eq!(last.items[0].reference, second);
    assert_eq!(last.items[0].investigation, b);
    assert_eq!(last.items[0].created_revision, page.revision);
    assert!(last.items[0].conditions.value.is_none());
    let bytes = project
        .read_value(&last.items[0].conditions.reference, 0, 16384)
        .unwrap();
    assert_eq!(bytes.bytes, serde_json::to_vec(&conditions).unwrap());
    assert_eq!(
        project
            .run(&second, QueryLimits::default())
            .unwrap()
            .conditions
            .value,
        Some(conditions)
    );
    assert_eq!(
        project
            .all_runs(QueryLimits::default(), None)
            .unwrap()
            .items
            .len(),
        3
    );
    assert!(
        project
            .requests(&first, ONE, None)
            .unwrap()
            .items
            .is_empty()
    );
    assert!(matches!(
        project.run(&project.reference("missing"), ONE),
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        project.requests(&project.reference("missing"), ONE, None),
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        project.runs(&a, ONE, Some(&cursor)),
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        project.requests(&first, ONE, Some(&cursor)),
        Err(Error::Conflict(_))
    ));

    let other = tempfile::tempdir().unwrap();
    let replaced = Project::create(other.path(), "p").unwrap();
    let inv = replaced
        .create_investigation("b", "other", json!({}))
        .unwrap();
    for id in ["one", "two", "later"] {
        replaced.create_run(&inv, id, json!(null)).unwrap();
    }
    assert!(matches!(
        replaced.all_runs(ONE, Some(&cursor)),
        Err(Error::ForeignProject)
    ));
}

#[test]
fn controls_remain_discoverable_across_recovery_without_mixing_live_status_into_pages() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::create(root.path(), "p").unwrap();
    let inv = project
        .create_investigation("i", "history", json!({}))
        .unwrap();
    let other = project.create_run(&inv, "s", json!(null)).unwrap();
    let controller = Controller::new(project.clone());
    let created = controller
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Create {
                run: hunin_core::control::NewRun {
                    investigation: hunin_core::control::Investigation::Existing(inv),
                    label: None,
                    conditions: json!({}),
                },
            },
        )
        .unwrap()
        .outcome;
    let run = created.run;
    let a = created.request;
    let b = controller
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Launch {
                run: run.clone(),
                arguments: json!({"argument":"private".repeat(500)}),
            },
        )
        .unwrap()
        .outcome
        .request;
    let page = project.requests(&run, ONE, None).unwrap();
    assert_eq!(page.items[0].request, a);
    assert_eq!(page.items[0].action, "create_run");
    assert_eq!(page.items[0].run, run);
    let cursor = page.continuation.unwrap();
    controller.dispatch(&b).unwrap();
    let cancel = controller
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Cancel {
                run: run.clone(),
                launch: b.clone(),
            },
        )
        .unwrap()
        .outcome
        .request;
    drop(controller);
    drop(project);

    let project = Project::open(root.path(), "p").unwrap();
    let last = project.requests(&run, ONE, Some(&cursor)).unwrap();
    assert_eq!(last.revision, page.revision);
    assert!(last.continuation.is_none());
    assert_eq!(last.items[0].request, b);
    assert_eq!(last.items[0].created_revision, page.revision);
    let encoded = serde_json::to_string(&last).unwrap();
    assert!(encoded.len() <= ONE.max_bytes);
    assert!(!encoded.contains("private"));
    let all = project
        .requests(&run, QueryLimits::default(), None)
        .unwrap();
    assert_eq!(all.items.len(), 3);
    assert!(all.revision > last.revision);
    let controller = Controller::new(project.clone());
    assert_eq!(
        controller.lookup(&last.items[0].request).unwrap().state,
        "uncertain"
    );
    assert_eq!(controller.lookup(&a).unwrap().state, "succeeded");
    assert_eq!(controller.lookup(&cancel).unwrap().state, "cancelled");
    assert_eq!(controller.launch_for_run(&run).unwrap().request, b);
    assert!(matches!(
        project.requests(&other, ONE, Some(&cursor)),
        Err(Error::Conflict(_))
    ));
    let foreign = Project::create(root.path(), "q").unwrap();
    assert!(matches!(foreign.run(&run, ONE), Err(Error::ForeignProject)));
    assert!(matches!(
        foreign.requests(&run, ONE, None),
        Err(Error::ForeignProject)
    ));
}

#[test]
fn condition_chunks_stay_bound_to_their_store_after_reopen_or_replacement() {
    let populate = |root: &std::path::Path, value: &str| {
        let project = Project::create(root, "p").unwrap();
        let investigation = project
            .create_investigation("i", "export", json!({}))
            .unwrap();
        project
            .create_run(&investigation, "r", json!(value.repeat(4096)))
            .unwrap();
        project
    };
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let project = populate(first.path(), "a");
    let runs = project.all_runs(ONE, None).unwrap();
    let conditions = &runs.items[0].conditions;
    assert!(conditions.value.is_none());
    let saved = serde_json::to_vec(&conditions.reference).unwrap();
    drop(project);

    let reference = serde_json::from_slice(&saved).unwrap();
    let reopened = Project::open(first.path(), "p").unwrap();
    assert_eq!(reopened.read_value(&reference, 1, 3).unwrap().bytes, b"aaa");

    // both roots use exactly the same project, row, revision, run id and byte count.
    let other = populate(second.path(), "b");
    assert!(matches!(
        other.read_value(&reference, 1, 3),
        Err(Error::ForeignProject)
    ));
    reopened.invalidate_bindings().unwrap();
    let restored = Project::open(first.path(), "p").unwrap();
    assert!(matches!(
        restored.read_value(&reference, 1, 3),
        Err(Error::ForeignProject)
    ));
}
