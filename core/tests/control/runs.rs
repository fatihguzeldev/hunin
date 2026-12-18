//! count committed control transitions separately from starts observed by a real workload.

use hunin_core::{
    control::{
        AcceptedRequest, Controller, Investigation, NewRun, RunIntent, RunRequest, Submission,
    },
    project::{Error, Project, Result},
};
use rusqlite::Connection;
use serde_json::json;
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};

fn project(root: &Path) -> Project {
    Project::open(root, "p").unwrap()
}

fn executable(root: &Path) -> PathBuf {
    root.join(format!("workload{}", env::consts::EXE_SUFFIX))
}

fn database(root: &Path) -> Connection {
    Connection::open(project(root).directory().join("project.sqlite")).unwrap()
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    Project::create(root, "p").unwrap();
    database(root)
        .execute_batch(
            "CREATE TABLE dispatch_log (id TEXT);
             CREATE TRIGGER track_dispatch AFTER UPDATE OF state ON control_requests
             WHEN NEW.state = 'dispatched'
             BEGIN INSERT INTO dispatch_log VALUES (NEW.id); END;",
        )
        .unwrap();
    // each fixture may unlink its program while other workers are starting.
    fs::copy(env::current_exe().unwrap(), executable(root)).unwrap();
    fs::write(root.join("starts"), []).unwrap();
    dir
}

fn counts(root: &Path, runs: usize, requests: usize, dispatches: usize, starts: usize) {
    let actual = database(root)
        .query_row(
            "SELECT (SELECT COUNT(*) FROM runs),
                    (SELECT COUNT(*) FROM control_requests),
                    (SELECT COUNT(*) FROM dispatch_log)",
            [],
            |row| Ok([row.get::<_, usize>(0)?, row.get(1)?, row.get(2)?]),
        )
        .unwrap();
    assert_eq!(actual, [runs, requests, dispatches]);
    assert_eq!(fs::read(root.join("starts")).unwrap(), vec![1; starts]);
}

#[test]
#[ignore = "child process for dispatch accounting tests"]
fn workload() {
    let path = env::var_os("HUNIN_START_LOG").expect("missing start log");
    let mut log = fs::OpenOptions::new().append(true).open(path).unwrap();
    log.write_all(&[1]).unwrap();
    log.sync_all().unwrap();
    if let Some(root) = env::var_os("HUNIN_WAIT_FOR_STOP") {
        pause(Path::new(&root));
    }
}

fn start(root: &Path) {
    let output = Command::new(executable(root))
        .args(["--ignored", "--exact", "runs::workload"])
        .env("HUNIN_START_LOG", root.join("starts"))
        .output()
        .unwrap();
    assert!(output.status.success(), "workload failed: {output:?}");
}

fn new_run() -> NewRun {
    NewRun {
        investigation: Investigation::New {
            name: "export".into(),
            metadata: json!({}),
        },
        label: Some("baseline".into()),
        conditions: json!({"input": "same"}),
    }
}

fn capture(root: &Path) -> RunRequest {
    RunRequest {
        project: project(root).binding(),
        request_id: Some(Project::new_id().unwrap()),
        intent: RunIntent::Capture {
            run: new_run(),
            arguments: json!({"program":executable(root),"check":["pixels","manifest"]}),
        },
    }
}

fn accept(c: &Controller, request: RunRequest) -> Result<AcceptedRequest> {
    let Submission::Accepted(accepted) = c.submit(request)? else {
        panic!("expected a keyed submission");
    };
    Ok(accepted)
}

// only the client that won acceptance can dispatch and start an external effect.
fn launch(root: &Path, c: Controller, request: RunRequest) -> Result<AcceptedRequest> {
    let accepted = accept(&c, request)?;
    if accepted.newly_accepted {
        let key = &accepted.outcome.request;
        let dispatch = c.dispatch(key).unwrap();
        start(root);
        c.complete(key, dispatch.generation, true, json!({"pixels":42}))
            .unwrap();
    }
    Ok(accepted)
}

fn race(root: &Path, requests: [RunRequest; 2]) -> [Result<AcceptedRequest>; 2] {
    let clients = requests.map(|r| (Controller::new(project(root)), r));
    let barrier = Barrier::new(2);
    thread::scope(|scope| {
        let jobs = clients.map(|(c, request)| {
            scope.spawn(|| {
                barrier.wait();
                launch(root, c, request)
            })
        });
        jobs.map(|job| job.join().unwrap())
    })
}

#[test]
fn missing_key_is_only_preparation_even_when_the_reply_is_lost() {
    let root = fixture();
    let mut input = capture(root.path());
    input.request_id = None;
    let prepare = || {
        let c = Controller::new(project(root.path()));
        let Submission::Prepared(request) = c.submit(input.clone()).unwrap() else {
            panic!("missing key must not start work");
        };
        request
    };
    let lost = prepare();
    let ready = prepare();
    assert_ne!(lost.request_id, ready.request_id);
    counts(root.path(), 0, 0, 0, 0);
    let key = ready.request_id.clone().unwrap();
    let c = Controller::new(project(root.path()));
    assert!(matches!(c.lookup_request(&key), Err(Error::NotFound(_))));
    let accepted = launch(root.path(), c, ready).unwrap();
    assert_eq!(accepted.outcome.request.id, key);
    counts(root.path(), 1, 1, 1, 1);
}

#[test]
fn concurrent_retries_share_one_launch_and_return_the_same_run() {
    let dir = fixture();
    let root = dir.path();
    let request = capture(root);
    let [a, b] = race(root, [request.clone(), request]).map(Result::unwrap);
    assert_eq!(a.outcome.run, b.outcome.run);
    assert_eq!(a.outcome.request, b.outcome.request);
    assert_ne!(a.newly_accepted, b.newly_accepted);
    counts(root, 1, 1, 1, 1);
}

#[test]
fn concurrent_intentional_repetitions_have_distinct_runs() {
    let dir = fixture();
    let root = dir.path();
    let [a, b] = race(root, [capture(root), capture(root)]).map(Result::unwrap);
    assert_ne!(a.outcome.run, b.outcome.run);
    assert!(a.newly_accepted && b.newly_accepted);
    counts(root, 2, 2, 2, 2);
}

fn race_conflicting_intents(root: &Path, requests: [RunRequest; 2]) -> AcceptedRequest {
    let results = race(root, requests.clone());
    let winner = results.iter().position(Result::is_ok).unwrap();
    let accepted = results[winner].as_ref().unwrap();
    assert!(accepted.newly_accepted);
    assert!(matches!(results[1 - winner], Err(Error::Conflict(_))));
    let c = Controller::new(project(root));
    let replay = accept(&c, requests[winner].clone()).unwrap();
    assert!(!replay.newly_accepted);
    assert_eq!(replay.outcome.run, accepted.outcome.run);
    assert_eq!(replay.outcome.state, "succeeded");
    assert!(matches!(
        accept(&c, requests[1 - winner].clone()),
        Err(Error::Conflict(_))
    ));
    replay
}

#[test]
fn changed_checks_under_the_same_key_have_one_winner() {
    let dir = fixture();
    let root = dir.path();
    let original = capture(root);
    let mut changed = original.clone();
    if let RunIntent::Capture { arguments, .. } = &mut changed.intent {
        arguments["check"] = json!(["pixels"]);
    }
    race_conflicting_intents(root, [original, changed]);
    counts(root, 1, 1, 1, 1);
}

#[test]
fn competing_launches_for_a_created_run_have_one_winner() {
    let dir = fixture();
    let root = dir.path();
    let mut create = capture(root);
    create.intent = RunIntent::Create { run: new_run() };
    let run = accept(&Controller::new(project(root)), create.clone())
        .unwrap()
        .outcome
        .run;
    counts(root, 1, 1, 0, 0);
    let launch = || RunRequest {
        request_id: Some(Project::new_id().unwrap()),
        project: create.project.clone(),
        intent: RunIntent::Launch {
            run: run.clone(),
            arguments: json!({"program":executable(root)}),
        },
    };
    let winner = race_conflicting_intents(root, [launch(), launch()]);
    assert_eq!(winner.outcome.run, run);
    let replay = accept(&Controller::new(project(root)), create).unwrap();
    assert!(!replay.newly_accepted);
    assert_eq!(replay.outcome.run, run);
    counts(root, 1, 2, 1, 1);
}

#[test]
fn interrupting_the_owner_write_rolls_back_the_entire_submission() {
    let dir = fixture();
    let root = dir.path();
    let request = capture(root);
    database(root)
        .execute_batch(
            "CREATE TRIGGER interrupt_submission AFTER INSERT ON control_owners
             BEGIN SELECT RAISE(ABORT, 'interrupted during acceptance'); END;",
        )
        .unwrap();
    let before = project(root).revision().unwrap();
    let error = accept(&Controller::new(project(root)), request.clone()).unwrap_err();
    assert!(
        error.to_string().contains("interrupted during acceptance"),
        "{error}"
    );
    check_rollback(root, request, before);
}

#[test]
fn killing_the_writer_during_acceptance_leaves_no_orphan_run() {
    let dir = fixture();
    let root = dir.path();
    let request = capture(root);
    // the first lock file appears after inserting the request. hold the
    // transaction open at owner registration until the parent sees the file.
    // even if the parent stalls, this trigger cannot commit the fixture.
    let marker = project(root).directory().join("control-owner-0.lock");
    assert!(!marker.exists());
    database(root)
        .execute_batch(
            "CREATE TRIGGER interrupt_submission AFTER INSERT ON control_owners
             BEGIN
               SELECT sum(n) FROM (WITH RECURSIVE delay(n) AS (
                 VALUES(1) UNION ALL SELECT n+1 FROM delay WHERE n<100000000
               ) SELECT n FROM delay);
               SELECT RAISE(ABORT, 'worker was not killed');
             END;",
        )
        .unwrap();
    let before = project(root).revision().unwrap();
    kill_worker_at(
        root,
        request.request_id.as_deref().unwrap(),
        "writing",
        &marker,
    );
    check_rollback(root, request, before);
}

fn check_rollback(root: &Path, request: RunRequest, before: u64) {
    database(root)
        .execute_batch("DROP TRIGGER interrupt_submission")
        .unwrap();
    let reopened = project(root);
    assert_eq!(reopened.revision().unwrap(), before);
    assert!(
        reopened
            .investigations(Default::default(), None)
            .unwrap()
            .items
            .is_empty()
    );
    counts(root, 0, 0, 0, 0);
    launch(root, Controller::new(reopened), request).unwrap();
    counts(root, 1, 1, 1, 1);
}

fn pause(root: &Path) {
    fs::write(root.join("ready"), []).unwrap();
    thread::sleep(Duration::from_secs(30));
    panic!("parent did not stop worker");
}

fn kill_at<T>(
    marker: &Path,
    mut child: std::process::Child,
    before_kill: impl FnOnce() -> Result<T>,
) -> T {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !marker.exists() {
        assert_eq!(child.try_wait().unwrap(), None);
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not reach the expected boundary");
        }
        thread::sleep(Duration::from_millis(5));
    }
    // reap even when the control under test returns an error.
    let outcome = before_kill();
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success());
    #[cfg(unix)]
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(9)
    );
    outcome.unwrap()
}

#[test]
#[ignore = "child process for capture interruption tests"]
fn capture_worker() {
    let path = env::var_os("HUNIN_RUN_ROOT").expect("missing parent fixture");
    let root = Path::new(&path);
    let point = env::var("HUNIN_RUN_POINT").unwrap();
    let mut request = capture(root);
    request.request_id = Some(env::var("HUNIN_RUN_KEY").unwrap());
    let c = Controller::new(project(root));
    let key = accept(&c, request).unwrap().outcome.request;
    if point == "accepted" {
        pause(root);
    }
    let dispatched = c.dispatch(&key).unwrap();
    if point == "dispatched" {
        pause(root);
    }
    start(root);
    if point == "started" {
        pause(root);
    }
    c.complete(&key, dispatched.generation, true, json!({"pixels":42}))
        .unwrap();
    pause(root);
}

#[test]
fn worker_killed_before_dispatch_leaves_a_cancelled_request() {
    assert_recovered("accepted", "cancelled", 0, 0);
}

#[test]
fn worker_killed_after_dispatch_leaves_uncertainty_even_when_the_start_log_is_empty() {
    assert_recovered("dispatched", "uncertain", 1, 0);
    assert_recovered("started", "uncertain", 1, 1);
}

#[test]
fn missing_reply_and_removed_executable_do_not_prevent_recovery() {
    assert_recovered("completed", "succeeded", 1, 1);
}

fn kill_worker_at(root: &Path, id: &str, point: &str, marker: &Path) {
    let worker = Command::new(env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "runs::capture_worker",
            "--nocapture",
        ])
        .env("HUNIN_RUN_ROOT", root)
        .env("HUNIN_RUN_KEY", id)
        .env("HUNIN_RUN_POINT", point)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    kill_at(marker, worker, || Ok(()));
}

fn assert_recovered(point: &str, state: &str, dispatches: usize, starts: usize) {
    let dir = fixture();
    let root = dir.path();
    let request = capture(root);
    let id = request.request_id.clone().unwrap();
    kill_worker_at(root, &id, point, &root.join("ready"));
    fs::remove_file(executable(root)).unwrap();

    let fresh = Controller::new(project(root));
    let prior = fresh.lookup_request(&id).unwrap();
    assert_eq!(prior.state, state, "{point}");
    let outcome = accept(&fresh, request).unwrap();
    assert!(!outcome.newly_accepted);
    assert_eq!(outcome.outcome.run, prior.run);
    assert_eq!(outcome.outcome.request, prior.request);
    assert_eq!(outcome.outcome.state, state);
    assert_eq!(outcome.outcome.result, prior.result);
    let details = prior.result.unwrap();
    if point == "completed" {
        assert_eq!(details, json!({"pixels":42}));
    } else {
        assert_eq!(details["interrupted"], true);
        assert_eq!(details["cleanup_pending"], state == "uncertain");
        assert_eq!(details["collection_complete"], false);
    }
    assert!(fresh.dispatch(&prior.request).is_err());
    counts(root, 1, 1, dispatches, starts);
}

#[test]
fn a_lost_cancellation_reply_does_not_issue_a_second_stop() {
    let dir = fixture();
    let root = dir.path();
    let control = Controller::new(project(root));
    let mut request = capture(root);
    let launch = accept(&control, request.clone()).unwrap().outcome;
    control.dispatch(&launch.request).unwrap();
    request.intent = RunIntent::Cancel {
        run: launch.run.clone(),
        launch: launch.request.clone(),
    };
    assert!(matches!(
        accept(&control, request.clone()),
        Err(Error::Conflict(_))
    ));
    request.request_id = Some(Project::new_id().unwrap());
    let child = Command::new(executable(root))
        .args(["--ignored", "--exact", "runs::workload", "--nocapture"])
        .env("HUNIN_START_LOG", root.join("starts"))
        .env("HUNIN_WAIT_FOR_STOP", root)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let dispatch = kill_at(&root.join("ready"), child, || {
        let cancel = accept(&control, request.clone())?;
        control.dispatch(&cancel.outcome.request)
    });
    let result = json!({"stopped":true});
    control
        .complete(&dispatch.request, dispatch.generation, true, result.clone())
        .unwrap();
    drop(control);

    let fresh = Controller::new(project(root));
    let retry = accept(&fresh, request).unwrap();
    assert!(!retry.newly_accepted);
    assert_eq!(retry.outcome.request, dispatch.request);
    assert_eq!(retry.outcome.run, launch.run);
    assert_eq!(retry.outcome.state, "succeeded");
    assert_eq!(retry.outcome.result, Some(result));
    assert!(fresh.dispatch(&dispatch.request).is_err());
    counts(root, 1, 2, 2, 1);
}

#[test]
fn an_empty_client_can_find_both_identical_inputs_including_interrupted_work() {
    let dir = fixture();
    let root = dir.path();
    launch(root, Controller::new(project(root)), capture(root)).unwrap();
    {
        let c = Controller::new(project(root));
        let unfinished = accept(&c, capture(root)).unwrap();
        c.dispatch(&unfinished.outcome.request).unwrap();
    }
    // reconnect with only the project, no request, run or investigation ids.
    let reopened = project(root);
    let control = Controller::new(reopened.clone());
    let runs = reopened.all_runs(Default::default(), None).unwrap().items;
    assert_eq!(runs.len(), 2);
    assert_ne!(runs[0].reference, runs[1].reference);
    let mut states = Vec::new();
    for run in runs {
        let info = reopened.run(&run.reference, Default::default()).unwrap();
        assert_eq!(info.label.as_deref(), Some("baseline"));
        assert_eq!(info.conditions.value, Some(new_run().conditions));
        assert!(info.created_at_ms.is_some());
        let keys = reopened
            .requests(&run.reference, Default::default(), None)
            .unwrap()
            .items;
        assert_eq!(keys.len(), 1);
        assert!(keys[0].created_revision.is_some());
        assert_eq!(keys[0].created_revision, info.created_revision);
        let found = control.lookup(&keys[0].request).unwrap();
        assert_eq!(found.run, run.reference);
        states.push(found.state);
    }
    states.sort();
    assert_eq!(states, ["succeeded", "uncertain"]);
    counts(root, 2, 2, 2, 1);
}

#[test]
fn a_stale_submission_cannot_create_work_in_another_store() {
    let original = fixture();
    let other = fixture();
    let stale = capture(original.path());
    project(original.path()).invalidate_bindings().unwrap();
    for dir in [&original, &other] {
        let c = Controller::new(project(dir.path()));
        assert!(matches!(
            c.submit(stale.clone()),
            Err(Error::ForeignProject)
        ));
        counts(dir.path(), 0, 0, 0, 0);
    }
}
