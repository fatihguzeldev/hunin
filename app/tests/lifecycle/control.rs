use super::plan;
use hunin_app::BeginCapture;
use hunin_core::control::Controller;
use hunin_core::project::Project;
use hunin_core::query::QueryLimits;

use std::fs;

#[test]
#[ignore = "requires selected HUNIN_PYTHON"]
fn terminal_control_fences_work_release_and_drop_confirms_owned_cleanup() {
    use hunin_core::control::RunIntent;
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "p").unwrap();
    let workload = directory.path().join("work.py");
    let marker = directory.path().join("ran");
    fs::write(
        &workload,
        format!(
            "def run():\n    open({:?}, 'w').write('ran')\n    return 1\n",
            marker.to_str().unwrap()
        ),
    )
    .unwrap();
    let plan = plan(&project, &workload);
    let request = plan.request.clone();
    let run = plan.run.clone();
    let BeginCapture::Started(mut capture) = hunin_app::begin(project.clone(), plan).unwrap()
    else {
        panic!("fresh capture")
    };
    let pid = capture.resource_source().definition().unwrap().metadata["instance"]["pid"]
        .as_u64()
        .unwrap() as u32;
    let controller = Controller::new(project.clone());
    controller
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Cancel {
                run: run.clone(),
                launch: request.clone(),
            },
        )
        .unwrap();
    assert!(capture.release().is_err());
    drop(capture);
    assert!(!marker.exists());
    assert!(hunin_platforms::inspect_process(pid).is_err());
    assert_eq!(controller.lookup(&request).unwrap().state, "reconciled");
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON"]
fn cancellation_before_and_during_work_has_a_durable_cleanup_outcome() {
    for release in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let project = Project::create(directory.path(), "p").unwrap();
        let workload = directory.path().join("work.py");
        fs::write(&workload, "def run():\n    while True: pass\n").unwrap();
        let plan = plan(&project, &workload);
        let request = plan.request.clone();
        let run = plan.run.clone();
        let BeginCapture::Started(mut capture) = hunin_app::begin(project.clone(), plan).unwrap()
        else {
            panic!("fresh capture")
        };
        let pid = capture.resource_source().definition().unwrap().metadata["instance"]["pid"]
            .as_u64()
            .unwrap() as u32;
        let mut foreign = Controller::new(project.clone())
            .request_key(&Project::new_id().unwrap())
            .unwrap();
        foreign.project = "foreign".into();
        assert!(capture.cancel(foreign).is_err());
        assert!(hunin_platforms::inspect_process(pid).is_ok());
        if release {
            capture.release().unwrap();
        }
        let cancel = Controller::new(project.clone())
            .request_key(&Project::new_id().unwrap())
            .unwrap();
        let outcome = capture.cancel(cancel.clone()).unwrap();
        assert_eq!(outcome.state, "succeeded");
        assert_eq!(outcome.result.as_ref().unwrap()["cleanup_pending"], false);
        assert!(hunin_platforms::inspect_process(pid).is_err());
        assert!(
            project
                .sources(&run, QueryLimits::default(), None)
                .unwrap()
                .items
                .iter()
                .all(|source| source.closed)
        );
        drop(capture);
        drop(project);
        let reopened = Project::open(directory.path(), "p").unwrap();
        let controller = Controller::new(reopened);
        assert_eq!(controller.lookup(&cancel).unwrap().state, "succeeded");
        assert_eq!(controller.lookup(&request).unwrap().state, "reconciled");
    }
}
