use hunin_app::{CaptureMetric, DeclaredInputs, compare_runs};
use hunin_core::{
    compare::{CheckOutcome, ComparisonStatus},
    control::{Controller, RunIntent},
    project::{Project, Reference},
    records::SourceDefinition,
};
use serde_json::{Value, json};

fn run(project: &Project, investigation: &Reference, id: &str, input: Value) -> Reference {
    capture(
        project,
        investigation,
        id,
        input,
        json!({"browser_kind":"Safari","conditions":{}}),
        "page run through promise settlement",
    )
}
fn capture(
    project: &Project,
    investigation: &Reference,
    id: &str,
    input: Value,
    arguments: Value,
    scope: &str,
) -> Reference {
    let run = project.create_run(investigation, id, input).unwrap();
    let controller = Controller::new(project.clone());
    let key = controller
        .submit_known(
            &hunin_core::project::Project::new_id().unwrap(),
            RunIntent::Launch {
                run: run.clone(),
                arguments,
            },
        )
        .unwrap()
        .outcome
        .request;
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
    controller.complete(&key,effect.generation,true,json!({"cpu_ns":"123","elapsed_ns":"456","cpu_scope":"selected process counters","elapsed_scope":scope,"controller_elapsed_ns":"999","resource_sources":["resources"],"collection_source":"code","source":"code","collection_complete":true,"application_success":true})).unwrap();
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
    let wider = capture(
        &project,
        &inv,
        "wider",
        json!({"input":"fixed"}),
        json!({"browser_kind":"Safari","conditions":{}}),
        "controller release through completion",
    );
    let mismatch = compare_runs(
        &project,
        &captures[..2],
        &[wider],
        CaptureMetric::CaptureElapsed,
    )
    .unwrap();
    assert_eq!(mismatch.summary.baseline_mean, 456.);
    assert_eq!(mismatch.summary.status, ComparisonStatus::Incompatible);
    assert_eq!(mismatch.summary.ratio, None);
    assert_eq!(mismatch.summary.difference, None);
    let missing = compare(&undeclared, CaptureMetric::CaptureElapsed);
    assert_eq!(missing.status, ComparisonStatus::Conditional);
    assert!(
        missing
            .conditions
            .iter()
            .any(|q| q.contains("input identity"))
    );
}

#[test]
fn capture_families_keep_instrumentation_scope_and_reject_imported_cpu() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let i = p.create_investigation("i", "cost", json!({})).unwrap();
    let compare = |args: Value, metric: CaptureMetric, prefix: &str| {
        let runs = (0..4)
            .map(|index| {
                capture(
                    &p,
                    &i,
                    &format!("{prefix}{index}"),
                    json!({"input":"fixed"}),
                    args.clone(),
                    "sdk callback through return",
                )
            })
            .collect::<Vec<_>>();
        compare_runs(&p, &runs[..2], &runs[2..], metric)
    };
    let sdk = json!({"sdk":1,"plan":{"runtime":"python","profile":false}});
    let answer = compare(sdk, CaptureMetric::ProcessCpu, "sdk").unwrap();
    assert_eq!(answer.summary.status, ComparisonStatus::Conditional);
    assert!(
        answer
            .summary
            .conditions
            .iter()
            .any(|q| q.contains("instrumentation"))
    );
    let direct = json!({"native_command":1,"language":"rust","input":"fixed"});
    let elapsed = compare(direct.clone(), CaptureMetric::CaptureElapsed, "direct").unwrap();
    assert_eq!(elapsed.summary.status, ComparisonStatus::Conditional);
    assert_eq!(
        elapsed.baseline.meaning.method,
        "command spawn through reap"
    );
    assert!(compare(direct, CaptureMetric::ProcessCpu, "no-cpu").is_err());
    for (prefix, plan) in [
        ("parser", json!({"import":1,"runtime":"python"})),
        ("unknown", json!({"sdk":2,"plan":{"runtime":"python"}})),
    ] {
        assert!(compare(plan, CaptureMetric::ProcessCpu, prefix).is_err());
    }
}
