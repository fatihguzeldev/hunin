use super::plan;
use hunin_app::BeginCapture;
use hunin_core::control::{Controller, RequestId};
use hunin_core::project::Project;
use hunin_core::query::{Query, QueryLimits};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::time::Duration;

const WORKLOAD: &str = r#"import os
import time
from pathlib import Path


def run():
    reader, writer = os.pipe()
    child = os.fork()
    if child == 0:
        os.close(reader)
        os.setsid()
        os.write(writer, b"1")
        os.close(writer)
        deadline = time.monotonic() + 15
        while not Path("release-holder").exists():
            if time.monotonic() >= deadline:
                os._exit(1)
            time.sleep(0.005)
        Path("descriptor-holder-done").write_text("done")
        os._exit(0)

    os.close(writer)
    ready = os.read(reader, 1)
    os.close(reader)
    if ready != b"1":
        raise RuntimeError("child did not detach")
    return {"detached_pid": child}
"#;

fn release_holder(area: &Path, detached: u32) {
    fs::write(area.join("release-holder"), "").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while hunin_platforms::inspect_process(detached).is_ok() {
        assert!(
            std::time::Instant::now() < deadline,
            "detached holder {detached} still present"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        fs::read_to_string(area.join("descriptor-holder-done")).unwrap(),
        "done"
    );
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON and POSIX fork/setsid"]
fn uncertain_cancel_retries_cleanup_without_terminating_a_detached_pipe_holder() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let workload = directory.path().join("work.py");
    fs::write(&workload, WORKLOAD).unwrap();
    let plan = plan(&project, &workload);
    let request = plan.request.clone();
    let BeginCapture::Started(mut capture) = hunin_app::begin(project.clone(), plan).unwrap()
    else {
        panic!("fresh capture")
    };
    capture.release().unwrap();
    let capture_area = fs::read_dir(project.directory().join("tmp"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let report_path = capture_area.join("runtime-report.json");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let report: serde_json::Value = loop {
        match fs::read(&report_path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(report) => break report,
                Err(error) if error.is_eof() => {}
                Err(error) => panic!("invalid application report: {error}"),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("cannot read application report: {error}"),
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    };
    let detached = report["output"]["detached_pid"].as_u64().unwrap() as u32;
    let cancel = RequestId {
        project: "p".into(),
        caller: "agent".into(),
        id: "cancel".into(),
    };
    let first = capture.cancel(cancel.clone()).unwrap();
    assert_eq!(first.state, "uncertain");
    assert!(
        hunin_platforms::inspect_process(detached).is_ok(),
        "a detached descriptor holder is outside the accepted process group"
    );
    assert!(capture_area.exists());
    assert_eq!(
        Controller::new(project.clone())
            .lookup(&request)
            .unwrap()
            .state,
        "uncertain"
    );
    release_holder(&capture_area, detached);
    let resolved = capture.cancel(cancel).unwrap();
    assert_eq!(resolved.state, "reconciled");
    assert_eq!(resolved.result.unwrap()["cleanup_pending"], false);
    assert_eq!(
        Controller::new(project).lookup(&request).unwrap().state,
        "reconciled"
    );
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON and POSIX fork/setsid"]
fn imported_capture_keeps_scratch_while_a_detached_descriptor_holder_is_unconfirmed() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let workload = directory.path().join("work.py");
    fs::write(&workload, WORKLOAD).unwrap();
    let plan = plan(&project, &workload);
    let request = plan.request.clone();
    let run = plan.run.clone();
    let BeginCapture::Started(mut capture) = hunin_app::begin(project.clone(), plan).unwrap()
    else {
        panic!("fresh capture")
    };
    let area = fs::read_dir(project.directory().join("tmp"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    capture.release().unwrap();
    let report = capture.finish(Duration::from_secs(10)).unwrap();
    assert!(report.application_success);
    assert!(!report.collection_complete);
    assert_eq!(report.request.state, "uncertain");
    assert!(
        area.exists(),
        "unconfirmed descriptor owner can still use scratch"
    );
    let retained = report.request.result.as_ref().unwrap()["late_completion"]["temporary_area"]
        .as_str()
        .expect("uncertain finalization must durably locate retained scratch");
    assert_eq!(Path::new(retained), area);
    let reopened = Project::open(directory.path(), "p").unwrap();
    let durable = Controller::new(reopened).lookup(&request).unwrap();
    assert_eq!(durable.state, "uncertain");
    assert_eq!(durable.result, report.request.result);
    let detached = report.application["output"]["detached_pid"]
        .as_u64()
        .unwrap() as u32;
    assert!(hunin_platforms::inspect_process(detached).is_ok());
    assert!(
        project
            .sources(&run, QueryLimits::default(), None)
            .unwrap()
            .items
            .iter()
            .all(|source| source.closed)
    );
    assert!(
        !project
            .query(&Query::new(run), QueryLimits::default(), None)
            .unwrap()
            .records
            .is_empty()
    );
    release_holder(&area, detached);
    // the last-use marker and process disappearance are caller-owned reconciliation evidence.
    fs::remove_dir_all(&area).unwrap();
    let controller = Controller::new(project);
    let facts = json!({
        "application_owned_scratch_use_finished": true,
        "temporary_area_removed": area
    });
    let result = controller.reconcile(&request, facts, true).unwrap();
    assert_eq!(result.state, "reconciled");
}
