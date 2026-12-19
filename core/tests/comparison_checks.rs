use hunin_core::{
    compare::CheckOutcome,
    control::{Controller, RunIntent},
    project::Project,
    query::{Context, Origin},
};
use serde_json::json;

#[test]
fn retained_checks_follow_corrections_and_the_run_has_one_launch() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let investigation = project
        .create_investigation("i", "work", json!({}))
        .unwrap();
    let run = project.create_run(&investigation, "r", json!({})).unwrap();
    let controller = Controller::new(project.clone());
    let launch = RunIntent::Launch {
        run: run.clone(),
        arguments: json!({}),
    };
    assert!(controller.launch_for_run(&run).is_err());
    let accepted = controller
        .submit_known(&Project::new_id().unwrap(), launch.clone())
        .unwrap();
    assert!(
        controller
            .submit_known(&Project::new_id().unwrap(), launch)
            .is_err()
    );
    assert_eq!(
        controller.launch_for_run(&run).unwrap().request,
        accepted.outcome.request
    );
    project
        .record_output_check(&run, "manifest", "manifest bytes", CheckOutcome::Passed)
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
                corrects: Some("manifest".into()),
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
fn ordinary_context_ids_and_inferred_corrections_cannot_certify_outputs() {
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
            value: json!({"scope":"bytes","outcome":"passed"}),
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
