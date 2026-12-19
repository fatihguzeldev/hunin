#[path = "../../../tests/support/native/output.rs"]
mod output;
#[path = "../../../tests/support/native/mod.rs"]
mod support;
use hunin_app::{BeginCapture, CaptureMetric, CapturePlan, begin, compare_runs};
use hunin_core::{
    compare::{CheckOutcome, ComparisonStatus},
    control::Controller,
    execution::PreparedLaunch,
    project::{Project, Reference},
    query::{Context, Direction, Origin, Query, QueryLimits, RecordRef, Relationship},
    records::{FieldSchema, FieldType, Record, RecordSchema, SourceDefinition},
};
use hunin_platforms::native::{Language, coverage::sha256};
use serde_json::json;
use std::{collections::BTreeMap, time::Duration};
#[cfg(target_os = "macos")]
use support::coverage_tools;
use support::{assets, compile};

fn known_function(
    project: &Project,
    run: &Reference,
    source: &str,
    language: Language,
    before: bool,
) -> (RecordRef, Record) {
    let mut query = Query::new(run.clone());
    query.source = Some(source.into());
    query.schema = Some(
        if cfg!(target_os = "macos") {
            "native.llvm_coverage.region"
        } else {
            "native.frame"
        }
        .into(),
    );
    let mut cursor = None;
    loop {
        let page = project
            .query(&query, QueryLimits::default(), cursor.as_ref())
            .unwrap();
        for entry in page.records {
            let record = entry
                .record
                .unwrap_or_else(|| project.record(&entry.reference, None).unwrap());
            if record
                .function
                .as_ref()
                .is_some_and(|name| name.contains("resize_preview"))
                && record.location.as_ref().is_some_and(|location| {
                    location.contains(if language == Language::Rust {
                        "preview.rs"
                    } else {
                        "preview.c"
                    })
                })
                && record.id.starts_with("before-") == before
            {
                #[cfg(target_os = "macos")]
                {
                    let mut function = entry.reference.clone();
                    function.id = record.payload["function_id"].as_str().unwrap().to_string();
                    let declaration = project.record(&function, None).unwrap();
                    assert_eq!(declaration.function, record.function);
                    return (function, declaration);
                }
                #[cfg(not(target_os = "macos"))]
                return (entry.reference, record);
            }
        }
        cursor = Some(
            page.continuation
                .expect("automatic function and source record"),
        );
    }
}
fn operation_source() -> SourceDefinition {
    SourceDefinition {
        id: "contributions".into(),
        target: None,
        clocks: Vec::new(),
        interpretation: "preview-fixture-driver/1".into(),
        metadata: json!({"origin":"contributed","meaning":"caller-defined application scope; not automatically inferred ownership"}),
        schemas: vec![RecordSchema {
            name: "preview.operation".into(),
            version: 1,
            description: "agent-defined batch and asset meaning".into(),
            fields: BTreeMap::from([(
                "asset".into(),
                FieldSchema {
                    kind: FieldType::String,
                    required: true,
                    unit: None,
                    meaning: "caller-selected input asset".into(),
                },
            )]),
        }],
    }
}
fn context_record() -> Record {
    Record {
        id: "batch".into(),
        schema: "preview.operation".into(),
        schema_version: 1,
        subject: "preview-batch".into(),
        operation: Some("preview-batch".into()),
        time: None,
        function: None,
        location: None,
        payload: json!({"asset":"alpha.ppm","origin":"contributed","scope":"one whole batch containing this asset; aggregate code evidence does not isolate this asset's cpu"}),
    }
}
fn investigation(language: Language) {
    let root = tempfile::tempdir().unwrap();
    let build = root.path().join("build");
    std::fs::create_dir(&build).unwrap();
    let (binary, compiler, build_arguments) = compile(language, &build, cfg!(target_os = "macos"));
    let input = root.path().join("assets");
    let expected = assets(&input);
    let hashes: Vec<_> = expected
        .iter()
        .map(|(name, _, _, _)| sha256(&input.join(name)).unwrap())
        .collect();
    let conditions = json!({"inputs":hashes,"repetitions":10000,"compiler":compiler,"build_arguments":build_arguments});
    let project = Project::create(root.path(), "native").unwrap();
    let inv = project
        .create_investigation("i", "directory preview batch", json!({}))
        .unwrap();
    #[cfg(target_os = "macos")]
    let (profdata, cov) = coverage_tools(language, &build);
    let mut retained = vec![];
    let mut runs = vec![];
    for variant in ["single", "redundant"] {
        for repetition in 0..2 {
            let id = format!("{variant}-{repetition}");
            let run = project.create_run(&inv, &id, conditions.clone()).unwrap();
            let output = root.path().join(&id);
            std::fs::create_dir(&output).unwrap();
            let request = Controller::new(project.clone())
                .request_key(&Project::new_id().unwrap())
                .unwrap();
            let plan = || CapturePlan {
                request: request.clone(),
                run: run.clone(),
                target: hunin_app::CaptureTarget::Native(hunin_app::NativeCapturePlan {
                    language,
                    conditions: conditions.clone(),
                    launch: PreparedLaunch {
                        program: binary.clone(),
                        args: vec![
                            input.display().to_string(),
                            output.display().to_string(),
                            variant.into(),
                        ],
                        directory: build.clone(),
                        environment: BTreeMap::from([(
                            "PREVIEW_REPETITIONS".into(),
                            "10000".into(),
                        )]),
                        stdout_limit: 65536,
                    },
                    #[cfg(target_os = "macos")]
                    llvm_profdata: profdata.clone(),
                    #[cfg(target_os = "macos")]
                    llvm_cov: cov.clone(),
                    #[cfg(windows)]
                    pdb: binary.with_extension("pdb"),
                }),
            };
            let BeginCapture::Started(mut capture) = begin(project.clone(), plan()).unwrap() else {
                panic!("fresh launch")
            };
            let code = capture.collection_source().id().to_owned();
            #[cfg(target_os = "macos")]
            assert_eq!(
                known_function(&project, &run, &code, language, true)
                    .1
                    .payload["count"],
                0
            );
            let contributions = project.register_source(&run, operation_source()).unwrap();
            contributions.append(&[context_record()]).unwrap();
            contributions
                .ready(json!({"origin":"caller driver"}))
                .unwrap();
            capture.release().unwrap();
            project.add_context(&run,Context{id:"live-asset-label".into(),subject:"preview-batch".into(),origin:Origin::Contributed,value:json!({"asset":"alpha.ppm","selection":"caller supplied while work is running"}),corrects:None}).unwrap();
            let report = capture.finish(Duration::from_secs(60)).unwrap();
            assert!(
                report.application_success && report.collection_complete,
                "{:?}",
                report.warnings
            );
            assert!(report.cpu_ns.parse::<u64>().unwrap() > 0 && report.resource_observations >= 2);
            let (reference, record) = known_function(&project, &run, &code, language, false);
            #[cfg(target_os = "macos")]
            assert_eq!(
                record.payload["count"],
                3 * 10000 * if variant == "single" { 1 } else { 2 }
            );
            project
                .add_relationship(
                    &run,
                    Relationship {
                        id: "batch-evidence".into(),
                        from: contributions.record_ref("batch"),
                        to: reference.clone(),
                        kind: "observed-within-batch-scope".into(),
                        origin: Origin::Contributed,
                        corrects: None,
                        metadata: json!({"scope":"whole measured batch"}),
                    },
                )
                .unwrap();
            for (endpoint, direction) in [
                (&reference, Direction::Reverse),
                (&contributions.record_ref("batch"), Direction::Forward),
            ] {
                assert_eq!(
                    project
                        .relationships(endpoint, direction, None, QueryLimits::default(), None)
                        .unwrap()
                        .relationships
                        .len(),
                    1
                );
            }
            let checks = output::check_outputs(&output, &expected);
            project
                .add_context(
                    &run,
                    Context {
                        id: "output-check".into(),
                        subject: "hunin.output-check".into(),
                        origin: Origin::Contributed,
                        value: checks,
                        corrects: None,
                    },
                )
                .unwrap();
            contributions.close(json!({"complete":true})).unwrap();
            assert!(matches!(
                begin(project.clone(), plan()).unwrap(),
                BeginCapture::Existing(_)
            ));
            retained.extend([
                (reference, record),
                (contributions.record_ref("batch"), context_record()),
            ]);
            runs.push(run);
        }
    }
    assert_eq!(
        std::fs::read_dir(project.directory().join("tmp"))
            .unwrap()
            .count(),
        0
    );
    drop(project);
    let reopened = Project::open(root.path(), "native").unwrap();
    for (reference, record) in retained {
        assert_eq!(reopened.record(&reference, None).unwrap(), record);
    }
    let cmp = compare_runs(&reopened, &runs[..2], &runs[2..], CaptureMetric::ProcessCpu).unwrap();
    assert!(cmp.summary.declared_output_checks_preserved);
    assert_eq!(
        cmp.summary.status,
        ComparisonStatus::Conditional,
        "arguments differ across launches"
    );
    reopened
        .record_output_check(
            &runs[2],
            "negative",
            "deliberately broken output",
            CheckOutcome::Failed,
        )
        .unwrap();
    assert!(
        !compare_runs(&reopened, &runs[..2], &runs[2..], CaptureMetric::ProcessCpu)
            .unwrap()
            .summary
            .declared_output_checks_preserved
    );
}
#[test]
#[ignore = "full native acceptance requires the selected host compiler/profiler environment; Linux requires PERFMON"]
fn c_directory_previews_use_core_control_observation_comparison_and_reopen() {
    investigation(Language::C);
}
#[test]
#[ignore = "full native acceptance requires the selected host compiler/profiler environment; Linux requires PERFMON"]
fn cpp_directory_previews_use_core_control_observation_comparison_and_reopen() {
    investigation(Language::Cpp);
}
#[test]
#[ignore = "full native acceptance requires the selected host compiler/profiler environment; macOS needs matching rust llvm-tools"]
fn rust_directory_previews_use_core_control_observation_comparison_and_reopen() {
    investigation(Language::Rust);
}
