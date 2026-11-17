use hunin_core::{
    compare::CheckOutcome,
    control::{Action, Controller, RequestId},
    project::Project,
    query::{Context, Origin},
};
use serde_json::json;

#[test]
fn retained_checks_follow_corrections_and_launch_selection_rejects_ambiguity() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let investigation = project
        .create_investigation("i", "work", json!({}))
        .unwrap();
    let run = project.create_run(&investigation, "r", json!({})).unwrap();
    let controller = Controller::new(project.clone());
    let request = |id: &str| RequestId {
        project: "p".into(),
        caller: "agent".into(),
        id: id.into(),
    };
    assert!(controller.launch_for_run(&run).is_err());
    controller
        .accept(&request("first"), &run, Action::Launch, json!({}))
        .unwrap();
    assert_eq!(
        controller.launch_for_run(&run).unwrap().request,
        request("first")
    );
    controller
        .accept(&request("second"), &run, Action::Launch, json!({}))
        .unwrap();
    assert!(controller.launch_for_run(&run).is_err());

    // Original projects wrote this check as an ordinary context contribution.
    project
        .add_context(
            &run,
            Context {
                id: "output-check".into(),
                subject: "batch".into(),
                origin: Origin::Contributed,
                value: json!({"scope":"manifest bytes","outcome":"passed"}),
                corrects: None,
            },
        )
        .unwrap();
    let first = project.revision().unwrap();
    project
        .add_context(
            &run,
            Context {
                id: "verify-again".into(),
                subject: "batch".into(),
                origin: Origin::Contributed,
                value: json!({"scope":"manifest bytes","outcome":"failed"}),
                corrects: Some("output-check".into()),
            },
        )
        .unwrap();
    project
        .record_output_check(&run, "pixel-check", "all pixels", CheckOutcome::Passed)
        .unwrap();
    let reopened = Project::open(directory.path(), "p").unwrap();
    assert_eq!(
        reopened.output_checks(&run, first).unwrap()["manifest bytes"],
        CheckOutcome::Passed
    );
    let checks = reopened
        .output_checks(&run, reopened.revision().unwrap())
        .unwrap();
    assert_eq!(checks["manifest bytes"], CheckOutcome::Failed);
    assert_eq!(checks["all pixels"], CheckOutcome::Passed);
}

#[test]
fn legacy_notes_and_inferred_corrections_cannot_certify_outputs() {
    let directory = tempfile::tempdir().unwrap();
    let p = Project::create(directory.path(), "p").unwrap();
    let i = p.create_investigation("i", "checks", json!({})).unwrap();
    let run = p.create_run(&i, "r", json!({})).unwrap();
    p.add_context(
        &run,
        Context {
            id: "output-check".into(),
            subject: "operation".into(),
            origin: Origin::Contributed,
            value: json!("old unstructured note"),
            corrects: None,
        },
    )
    .unwrap();
    assert!(
        p.output_checks(&run, p.revision().unwrap())
            .unwrap()
            .is_empty()
    );
    p.record_output_check(&run, "actual", "digest", CheckOutcome::Failed)
        .unwrap();
    p.add_context(
        &run,
        Context {
            id: "guess".into(),
            subject: "operation".into(),
            origin: Origin::Inferred,
            value: json!({"scope":"digest","outcome":"passed"}),
            corrects: Some("actual".into()),
        },
    )
    .unwrap();
    assert_eq!(
        p.output_checks(&run, p.revision().unwrap()).unwrap()["digest"],
        CheckOutcome::Missing
    );
}
