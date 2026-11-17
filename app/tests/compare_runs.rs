use hunin_app::{CaptureMetric, DeclaredInputs, compare_runs};
use hunin_core::{
    compare::{CheckOutcome, ComparisonStatus},
    control::{Action, Controller, RequestId},
    project::{Project, Reference},
    records::SourceDefinition,
};
use serde_json::{Value, json};

fn run(project: &Project, investigation: &Reference, id: &str, input: Value) -> Reference {
    let run = project.create_run(investigation, id, input).unwrap();
    let controller = Controller::new(project.clone());
    let key = RequestId {
        project: project.id().into(),
        caller: "test".into(),
        id: id.into(),
    };
    controller
        .accept(
            &key,
            &run,
            Action::Launch,
            json!({"browser_kind":"Safari","conditions":{}}),
        )
        .unwrap();
    let effect = controller.dispatch(&key).unwrap();
    for (id, metadata) in [
        (
            "resources",
            json!({"platform":"macos","instance":{"boot_identity":"boot-a"}}),
        ),
        (
            "code",
            json!({"preparation_artifacts":{"sha256":{"workload":"fixed"}},"resource_population":{"resource_scope":"browser process set"}}),
        ),
    ] {
        let source = project
            .register_source(
                &run,
                SourceDefinition {
                    id: id.into(),
                    target: None,
                    schemas: vec![],
                    clocks: vec![],
                    interpretation: "test".into(),
                    metadata,
                },
            )
            .unwrap();
        source.close(json!({"complete":true})).unwrap();
    }
    controller.complete(&key,effect.generation,true,json!({"cpu_ns":"123","elapsed_ns":"456","cpu_scope":"selected process counters","elapsed_scope":"controller interval","resource_sources":["resources"],"collection_source":"code","collection_complete":true,"application_success":true})).unwrap();
    project
        .record_output_check(&run, "ok", "sorted output digest", CheckOutcome::Passed)
        .unwrap();
    run
}

#[test]
fn shared_process_measurements_and_undeclared_inputs_stay_conditional_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let inv = project
        .create_investigation("i", "browser", json!({}))
        .unwrap();
    let captures = (0..4)
        .map(|i| {
            run(
                &project,
                &inv,
                &format!("run-{i}"),
                json!({"input":"fixed"}),
            )
        })
        .collect::<Vec<_>>();
    let undeclared = (0..4)
        .map(|i| {
            run(
                &project,
                &inv,
                &format!("unknown-{i}"),
                json!({"runtime":"safari"}),
            )
        })
        .collect::<Vec<_>>();
    let other = run(&project, &inv, "other", json!({"input":"different"}));
    drop(project);
    let project = Project::open(dir.path(), "p").unwrap();
    let compare = |runs: &[Reference], metric| {
        compare_runs(&project, &runs[..2], &runs[2..], metric)
            .unwrap()
            .summary
    };
    let inputs = |a: &[Reference], b: &[Reference]| {
        compare_runs(&project, a, b, CaptureMetric::CaptureElapsed)
            .unwrap()
            .inputs
    };
    assert_eq!(
        inputs(&captures[..2], &captures[2..]),
        DeclaredInputs::Match
    );
    assert_eq!(inputs(&captures[..2], &[other]), DeclaredInputs::Differ);
    assert_eq!(
        inputs(&captures[..2], &undeclared[2..]),
        DeclaredInputs::Unknown
    );
    let cpu = compare(&captures, CaptureMetric::ProcessCpu);
    assert_eq!(cpu.status, ComparisonStatus::Conditional);
    assert!(
        cpu.conditions
            .iter()
            .any(|q| q.contains("shared application"))
    );
    assert_eq!(
        compare(&captures, CaptureMetric::CaptureElapsed).status,
        ComparisonStatus::Compatible
    );
    let missing = compare(&undeclared, CaptureMetric::CaptureElapsed);
    assert_eq!(missing.status, ComparisonStatus::Conditional);
    assert!(
        missing
            .conditions
            .iter()
            .any(|q| q.contains("input identity"))
    );
}
