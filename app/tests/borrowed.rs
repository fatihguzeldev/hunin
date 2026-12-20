use hunin_app::{
    Error,
    borrowed::{self, BeginObservation, Observation, ProcessInstance, inspect_process},
};
use hunin_core::{
    control::{Controller, Investigation, NewRun},
    project::{Error as CoreError, Project},
    query::Query,
};
use hunin_platforms::process::ErrorKind;
use serde_json::json;
use std::{
    env,
    io::Write,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

fn key() -> String {
    Project::new_id().unwrap()
}

fn begin(
    project: &Project,
    id: &str,
    instance: &ProcessInstance,
) -> Result<BeginObservation, Error> {
    borrowed::begin(
        project,
        project.binding(),
        id.into(),
        NewRun {
            investigation: Investigation::New {
                name: "desktop".into(),
                metadata: json!({}),
            },
            label: None,
            conditions: json!({"phase":"interactive"}),
        },
        instance.clone(),
    )
}

fn start(project: &Project, id: &str, instance: &ProcessInstance) -> Box<Observation> {
    let BeginObservation::Started(owner) = begin(project, id, instance).unwrap() else {
        panic!("expected new observation")
    };
    owner
}

fn fixture(role: &str) -> Command {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["--ignored", "--exact", "fixture_process", "--nocapture"])
        .env("HUNIN_BORROWED_FIXTURE", role)
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
    command
}

#[test]
#[ignore = "child process for borrowed process tests"]
fn fixture_process() {
    match env::var("HUNIN_BORROWED_FIXTURE").as_deref() {
        Ok("target") => {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "still responsive");
        }
        Ok("owner") => {
            let project = Project::open(env::var_os("HUNIN_ROOT").unwrap(), "p").unwrap();
            let instance = serde_json::from_str(&env::var("HUNIN_TARGET").unwrap()).unwrap();
            let _owner = start(&project, &env::var("HUNIN_KEY").unwrap(), &instance);
            std::process::exit(23);
        }
        _ => panic!("missing or unknown fixture role"),
    }
}

fn finish(mut child: Child) {
    assert!(child.try_wait().unwrap().is_none());
    writeln!(child.stdin.take().unwrap(), "still responsive").unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn a_failed_source_close_keeps_both_detach_effects_recoverable() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let p = Project::create(root, "p").unwrap();
    let binding = p.binding();
    let instance = inspect_process(std::process::id()).unwrap();
    let mut owner = start(&p, &key(), &instance);
    let attach = owner.attachment().request.clone();
    let db = rusqlite::Connection::open(p.directory().join("project.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_close BEFORE UPDATE OF closed ON sources
        BEGIN SELECT RAISE(ABORT, 'close failed'); END;",
    )
    .unwrap();
    let stop = owner.stop(key()).unwrap();
    db.execute_batch("DROP TRIGGER fail_close").unwrap();
    drop((db, owner, p));

    let reopened = Project::open_bound(root, &binding).unwrap();
    let controller = Controller::new(reopened.clone());
    for request in [attach, stop.request] {
        let outcome = controller.lookup(&request).unwrap();
        assert_eq!(outcome.state, "uncertain", "{outcome:?}");
        controller
            .reconcile(&request, json!({"observer":"gone"}), true)
            .unwrap();
    }
    let report = reopened.storage_report().unwrap();
    assert_eq!((report.open_sources, report.unresolved), (0, 0));
    drop((controller, reopened));
    Project::retire(root, &binding, report.revision).unwrap();
}

#[test]
fn detach_and_cancel_replay_without_waiting_or_reopening_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let peer = Project::open_bound(dir.path(), &p.binding()).unwrap();
    for cancel in [false, true] {
        let child = fixture("target").spawn().unwrap();
        let instance = inspect_process(child.id()).unwrap();
        assert!(
            borrowed::discover_processes()
                .unwrap()
                .processes
                .iter()
                .any(|i| i.same_instance(&instance))
        );
        let id = key();
        let mut owner = start(&p, &id, &instance);
        let run = owner.attachment().run.clone();
        let status = owner.source().status().unwrap();
        assert!(status.ready && !status.closed);
        assert_eq!(status.definition.target.as_ref(), Some(owner.target()));
        assert_eq!(status.definition.metadata["ownership"], "borrowed");
        assert!(
            status.definition.metadata["code_profile"]
                .as_str()
                .unwrap()
                .contains("unavailable")
        );
        let BeginObservation::Existing(live) = begin(&peer, &id, &instance).unwrap() else {
            panic!()
        };
        assert_eq!(live.state, "dispatched");
        assert_eq!(live.run, run);
        let sample = owner.snapshot().unwrap();
        assert!(sample.instance.same_instance(&instance));
        assert!(!sample.memory.is_empty());
        let stop_id = key();
        let detach = |o: &mut Observation| {
            if cancel {
                o.cancel(stop_id.clone())
            } else {
                o.stop(stop_id.clone())
            }
        };
        let before = Instant::now();
        let stopped = detach(&mut owner).unwrap();
        assert!(before.elapsed() < Duration::from_secs(5));
        assert_eq!(stopped.state, "succeeded");
        assert_eq!(stopped.action, if cancel { "cancel" } else { "stop" });
        let report = stopped.result.unwrap();
        assert_eq!(report["collection_complete"], !cancel);
        assert_eq!(report["application_outcome"], "unknown");
        assert_eq!(report["series_count"], 2);
        assert_eq!(report["last_acquisition"], json!(sample.acquired));
        assert_eq!(
            owner.source().status().unwrap().outcome.as_ref(),
            Some(&report)
        );
        assert!(owner.snapshot().is_err());
        finish(child);
        let revision = p.revision().unwrap();
        assert_eq!(detach(&mut owner).unwrap().result, Some(report));
        assert!(owner.stop(key()).is_err());
        let BeginObservation::Existing(retry) = begin(&peer, &id, &instance).unwrap() else {
            panic!()
        };
        assert_eq!(retry.run, run);
        assert_eq!(retry.state, "reconciled");
        assert_eq!(retry.result.unwrap()["cleanup_pending"], false);
        let records = peer
            .query(&Query::new(run), Default::default(), None)
            .unwrap()
            .records;
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].record.as_ref().unwrap().payload, json!(sample));
        assert_eq!(p.revision().unwrap(), revision);
    }
}

#[test]
fn a_stale_instance_fails_before_readiness_and_cannot_be_retargeted() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let target = fixture("target").spawn().unwrap();
    let sentinel = fixture("target").spawn().unwrap();
    let actual = inspect_process(target.id()).unwrap();
    let mut stale = actual.clone();
    stale.start_identity.push_str("-replaced");
    let id = key();
    assert!(
        matches!(begin(&p, &id, &stale),Err(Error::Platform(e)) if e.kind==ErrorKind::InstanceChanged)
    );
    assert!(matches!(
        begin(&p, &id, &actual),
        Err(Error::Core(CoreError::Conflict(_)))
    ));
    let BeginObservation::Existing(retry) = begin(&p, &id, &stale).unwrap() else {
        panic!()
    };
    assert_eq!(retry.state, "failed");
    assert_eq!(retry.result.unwrap()["error"]["kind"], "instance_changed");
    assert!(
        p.sources(&retry.run, Default::default(), None)
            .unwrap()
            .items
            .is_empty()
    );
    finish(target);
    finish(sentinel);
}

#[test]
fn target_exit_closes_the_series_with_a_gap_and_no_fabricated_zero() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let target = fixture("target").spawn().unwrap();
    let id = key();
    let mut owner = start(&p, &id, &inspect_process(target.id()).unwrap());
    finish(target);
    assert!(matches!(owner.snapshot(), Err(Error::Platform(_))));
    assert!(owner.snapshot().is_err());
    let status = owner.source().status().unwrap();
    assert!(status.closed);
    assert_eq!(status.gap_count, 1);
    assert_eq!(status.outcome.unwrap()["complete"], false);
    let result = Controller::new(p.clone()).lookup_request(&id).unwrap();
    assert_eq!(result.state, "failed");
    let report = result.result.unwrap();
    assert_eq!(report["ownership"], "borrowed");
    assert_eq!(report["series_count"], 1);
    assert_eq!(report["collection_complete"], false);
    assert_eq!(report["cleanup_pending"], false);
    assert!(report["first_acquisition"].is_object());
    assert_eq!(report["first_acquisition"], report["last_acquisition"]);
    assert_eq!(
        p.query(&Query::new(result.run), Default::default(), None)
            .unwrap()
            .records
            .len(),
        1
    );
}

#[test]
fn ending_the_owner_or_losing_it_keeps_the_prefix_and_target() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let target = fixture("target").spawn().unwrap();
    let instance = inspect_process(target.id()).unwrap();
    for mode in ["disconnect", "drop", "crash"] {
        let id = key();
        match mode {
            "disconnect" => {
                start(&p, &id, &instance).disconnect().unwrap();
            }
            "drop" => drop(start(&p, &id, &instance)),
            _ => {
                let status = fixture("owner")
                    .env("HUNIN_ROOT", dir.path())
                    .env("HUNIN_TARGET", serde_json::to_string(&instance).unwrap())
                    .env("HUNIN_KEY", &id)
                    .status()
                    .unwrap();
                assert_eq!(status.code(), Some(23));
            }
        }
        let peer = Project::open_bound(dir.path(), &p.binding()).unwrap();
        let BeginObservation::Existing(retry) = begin(&peer, &id, &instance).unwrap() else {
            panic!()
        };
        assert_eq!(
            retry.state,
            if mode == "crash" {
                "uncertain"
            } else {
                "failed"
            }
        );
        assert_eq!(retry.result.unwrap()["cleanup_pending"], mode == "crash");
        let sources = peer.sources(&retry.run, Default::default(), None).unwrap();
        assert_eq!(sources.items.len(), 1);
        assert!(sources.items[0].closed);
        assert_eq!(
            peer.query(&Query::new(retry.run), Default::default(), None)
                .unwrap()
                .records
                .len(),
            1
        );
        assert!(instance.same_instance(&inspect_process(target.id()).unwrap()));
    }
    finish(target);
}

#[test]
fn an_earlier_source_failure_cannot_be_overwritten_by_stop() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let target = fixture("target").spawn().unwrap();
    let mut owner = start(&p, &key(), &inspect_process(target.id()).unwrap());
    let prior = json!({"complete":false,"reason":"collector lost"});
    owner.source().close(prior.clone()).unwrap();
    let control = owner.stop(key()).unwrap();
    assert_eq!(control.state, "failed");
    assert_eq!(control.result.unwrap()["collection_complete"], false);
    assert_eq!(owner.source().status().unwrap().outcome, Some(prior));
    finish(target);
}
