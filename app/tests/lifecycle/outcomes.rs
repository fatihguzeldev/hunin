use super::{plan, scratch_area, wait_for_report};
use hunin_app::BeginCapture;
use hunin_core::control::Controller;
use hunin_core::project::Project;
use hunin_core::query::{Query, QueryLimits};
use hunin_core::records::SourceDefinition;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

#[test]
#[ignore = "requires selected HUNIN_PYTHON"]
fn failed_half_preparation_closes_its_sources_and_leaves_preexisting_source_alone() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let workload = directory.path().join("work.py");
    fs::write(&workload, "def run(): return 1\n").unwrap();
    let plan = plan(&project, &workload);
    let request = plan.request.clone();
    let run = plan.run.clone();
    let prefix = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&json!({"caller":request.caller,"id":request.id})).unwrap()
        )
    );
    let existing = project
        .register_source(
            &run,
            SourceDefinition {
                id: format!("code-{prefix}"),
                target: None,
                schemas: vec![],
                clocks: vec![],
                interpretation: "unrelated-existing-source".into(),
                metadata: json!({}),
            },
        )
        .unwrap();
    assert!(hunin_app::begin(project.clone(), plan).is_err());
    let sources = project.sources(&run, QueryLimits::default(), None).unwrap();
    assert_eq!(sources.items.len(), 2);
    assert!(
        sources
            .items
            .iter()
            .find(|source| source.id.starts_with("resources-"))
            .unwrap()
            .closed
    );
    assert!(!existing.status().unwrap().closed);
    let outcome = Controller::new(project.clone()).lookup(&request).unwrap();
    assert_eq!(outcome.state, "failed");
    assert_eq!(outcome.result.unwrap()["cleanup_pending"], false);
    assert_eq!(
        fs::read_dir(project.directory().join("tmp"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON"]
fn application_failure_cannot_become_a_successful_capture_outcome() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let workload = directory.path().join("work.py");
    fs::write(
        &workload,
        "def run(): raise RuntimeError('controlled failure')\n",
    )
    .unwrap();
    let plan = plan(&project, &workload);
    let run = plan.run.clone();
    let BeginCapture::Started(mut capture) = hunin_app::begin(project.clone(), plan).unwrap()
    else {
        panic!("fresh capture")
    };
    capture.release().unwrap();
    let report = capture.finish(Duration::from_secs(10)).unwrap();
    assert_eq!(report.application["outcome"], "application_failed");
    assert_eq!(report.request.state, "failed");
    assert!(
        !project
            .query(&Query::new(run), QueryLimits::default(), None)
            .unwrap()
            .records
            .is_empty()
    );
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON"]
fn resolved_request_retry_survives_deleted_original_workload_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let workload = directory.path().join("work.py");
    fs::write(&workload, "def run(): return 1\n").unwrap();
    let request = plan(&project, &workload).request;
    let BeginCapture::Started(mut capture) =
        hunin_app::begin(project.clone(), plan(&project, &workload)).unwrap()
    else {
        panic!("fresh capture")
    };
    capture.release().unwrap();
    capture.finish(Duration::from_secs(10)).unwrap();
    fs::remove_file(&workload).unwrap();
    drop(project);
    let reopened = Project::open(directory.path(), "p").unwrap();
    let BeginCapture::Existing(existing) =
        hunin_app::begin(reopened.clone(), plan(&reopened, &workload)).unwrap()
    else {
        panic!("resolved identity must not launch again")
    };
    assert_eq!(existing.request, request);
    assert_eq!(existing.state, "succeeded");
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON"]
fn a_failed_recording_keeps_valid_resources_and_closes_the_failed_source() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let workload = directory.path().join("work.py");
    fs::write(&workload, "def run(): return 1\n").unwrap();
    let plan = plan(&project, &workload);
    let request = plan.request.clone();
    let run = plan.run.clone();
    let BeginCapture::Started(mut capture) = hunin_app::begin(project.clone(), plan).unwrap()
    else {
        panic!("fresh capture")
    };
    capture.release().unwrap();
    let capture_area = scratch_area(&project);
    wait_for_report(&capture_area);
    fs::write(capture_area.join("runtime-profile.json"), "{truncated").unwrap();
    assert!(capture.finish(Duration::from_secs(10)).is_err());
    assert_eq!(
        Controller::new(project.clone())
            .lookup(&request)
            .unwrap()
            .state,
        "failed"
    );
    assert!(
        project
            .sources(&run, QueryLimits::default(), None)
            .unwrap()
            .items
            .iter()
            .all(|source| source.closed)
    );
    let mut query = Query::new(run);
    query.schema = Some("platform.process_resources".into());
    assert!(
        !project
            .query(&query, QueryLimits::default(), None)
            .unwrap()
            .records
            .is_empty()
    );
    let outcome = Controller::new(project.clone()).lookup(&request).unwrap();
    let retained = PathBuf::from(
        outcome.result.as_ref().unwrap()["temporary_area"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(outcome.result.as_ref().unwrap()["cleanup_pending"], false);
    assert_eq!(
        outcome.result.as_ref().unwrap()["source_inputs_retained_for_retry"],
        true
    );
    assert!(retained.join("runtime-profile.json").is_file());
    assert!(retained.starts_with(project.directory().join("tmp")));
}

#[test]
#[cfg(unix)]
fn readiness_failure_records_failed_intent_and_removes_preparation_scratch() {
    use hunin_app::CapturePlan;

    use hunin_runtimes::RuntimeKind;
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let investigation = project
        .create_investigation("i", "failed readiness", json!({}))
        .unwrap();
    let run = project.create_run(&investigation, "r", json!({})).unwrap();
    let workload = directory.path().join("work.py");
    fs::write(&workload, "def run(): return 1\n").unwrap();
    let request = Controller::new(project.clone())
        .request_key(&Project::new_id().unwrap())
        .unwrap();
    let plan = || CapturePlan {
        request: request.clone(),
        run: run.clone(),
        target: hunin_app::CaptureTarget::Runtime(hunin_app::RuntimeCapturePlan {
            python_script: None,
            runtime: RuntimeKind::CPython,
            executable: PathBuf::from("/usr/bin/false"),
            workload: workload.clone(),
            conditions: json!({}),
            environment: std::collections::BTreeMap::new(),
            read_paths: vec![],
            write_paths: vec![],
            xdebug_extension: None,
        }),
    };
    assert!(hunin_app::begin(project.clone(), plan()).is_err());
    let outcome = Controller::new(project.clone()).lookup(&request).unwrap();
    assert_eq!(outcome.state, "failed");
    assert_eq!(outcome.result.unwrap()["cleanup_pending"], false);
    assert!(
        project
            .sources(&run, QueryLimits::default(), None)
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        fs::read_dir(project.directory().join("tmp"))
            .unwrap()
            .count(),
        0
    );
    let controller = Controller::new(project.clone());
    let mut duplicate = plan();
    duplicate.request = controller.request_key(&Project::new_id().unwrap()).unwrap();
    assert!(matches!(
        hunin_app::begin(project.clone(), duplicate),
        Err(hunin_app::Error::Core(
            hunin_core::project::Error::Conflict(_)
        ))
    ));
    assert!(matches!(
        hunin_app::begin(project, plan()).unwrap(),
        BeginCapture::Existing(_)
    ));
}
