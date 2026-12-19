use super::{plan, scratch_area, wait_for_report};
use hunin_app::BeginCapture;
use hunin_core::control::Controller;
use hunin_core::project::Project;
use hunin_core::query::{Query, QueryLimits};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::time::Duration;

struct DeleteBlocker {
    #[cfg(unix)]
    directory: std::path::PathBuf,
    #[cfg(windows)]
    _file: fs::File,
}

impl DeleteBlocker {
    fn new(area: &Path) -> Self {
        let directory = area.join("protected");
        fs::create_dir(&directory).unwrap();
        let file = directory.join("retained");
        fs::write(&file, "owned scratch").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
            assert!(fs::remove_file(&file).is_err());
            Self { directory }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let handle = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&file)
                .unwrap();
            assert!(fs::remove_file(&file).is_err());
            Self { _file: handle }
        }
    }
}

#[cfg(unix)]
impl Drop for DeleteBlocker {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700));
    }
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON and enforced delete permissions or share modes"]
fn failed_finalization_delete_retains_a_durable_cleanup_locator() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let workload = directory.path().join("work.py");
    fs::write(&workload, "def run(): return 42\n").unwrap();
    let plan = plan(&project, &workload);
    let request = plan.request.clone();
    let run = plan.run.clone();
    let BeginCapture::Started(mut capture) = hunin_app::begin(project.clone(), plan).unwrap()
    else {
        panic!("fresh capture")
    };
    let area = scratch_area(&project);
    capture.release().unwrap();
    wait_for_report(&area);
    let blocker = DeleteBlocker::new(&area);
    let result = capture.finish(Duration::from_secs(5));
    drop(blocker);
    assert!(result.is_err());
    assert!(area.exists());
    let reopened = Project::open(directory.path(), "p").unwrap();
    let controller = Controller::new(reopened.clone());
    let outcome = controller.lookup(&request).unwrap();
    assert_eq!(outcome.state, "uncertain");
    assert_eq!(outcome.result.as_ref().unwrap()["cleanup_pending"], true);
    assert_eq!(
        outcome.result.as_ref().unwrap()["late_completion"]["temporary_area"],
        area.to_string_lossy().as_ref()
    );
    assert!(
        !reopened
            .query(&Query::new(run), QueryLimits::default(), None)
            .unwrap()
            .records
            .is_empty()
    );
    fs::remove_dir_all(&area).unwrap();
    let evidence = json!({"temporary_area_removed":area});
    assert!(matches!(
        controller.reconcile(&request, evidence.clone(), true),
        Err(hunin_core::project::Error::Conflict(_))
    ));
    drop(project);
    assert_eq!(
        controller
            .reconcile(&request, evidence, true)
            .unwrap()
            .state,
        "reconciled"
    );
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON and enforced delete permissions or share modes"]
fn failed_cancellation_delete_keeps_its_locator_across_cleanup_retries() {
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let workload = directory.path().join("work.py");
    fs::write(
        &workload,
        "import time\ndef run():\n    time.sleep(5)\n    return 42\n",
    )
    .unwrap();
    let plan = plan(&project, &workload);
    let request = plan.request.clone();
    let BeginCapture::Started(mut capture) = hunin_app::begin(project.clone(), plan).unwrap()
    else {
        panic!("fresh capture")
    };
    capture.release().unwrap();
    let area = scratch_area(&project);
    let blocker = DeleteBlocker::new(&area);
    let cancel = Controller::new(project.clone())
        .request_key(&Project::new_id().unwrap())
        .unwrap();
    let first = capture.cancel(cancel.clone());
    let second = capture.cancel(cancel.clone());
    drop(blocker);
    for outcome in [first.unwrap(), second.unwrap()] {
        assert_eq!(outcome.state, "uncertain");
        assert_eq!(outcome.result.as_ref().unwrap()["cleanup_pending"], true);
        assert_eq!(
            outcome.result.as_ref().unwrap()["late_completion"]["temporary_area"],
            area.to_string_lossy().as_ref()
        );
    }
    let reopened = Project::open(directory.path(), "p").unwrap();
    assert_eq!(
        Controller::new(reopened).lookup(&cancel).unwrap().state,
        "uncertain"
    );
    let resolved = capture.cancel(cancel).unwrap();
    assert_eq!(resolved.state, "reconciled");
    assert_eq!(resolved.result.unwrap()["cleanup_pending"], false);
    assert!(!area.exists());
    assert_eq!(
        Controller::new(project).lookup(&request).unwrap().state,
        "reconciled"
    );
}
