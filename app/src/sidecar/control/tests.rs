use super::*;
use hunin_runtimes::sdk::Runtime;

fn wait(state: &State, id: &str, phase: &str) -> Value {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let receipt = state.receipt(id).unwrap().unwrap();
        if receipt["phase"] == phase {
            return receipt;
        }
        assert!(Instant::now() < until, "{receipt}");
        thread::sleep(POLL);
    }
}

fn send(project: &Project, state: &mut State, job: &Value, action: &str) -> Value {
    let a = json!({"request_id":Project::new_id().unwrap(),"action":action,"run":job["receipt"]["run"],"launch":job["receipt"]["request_id"]});
    if is_live(action) {
        let root = project.directory().parent().unwrap().parent().unwrap();
        return live(root, &project.binding(), &a, Instant::now()).unwrap();
    }
    assert!(state.reserve("control", &a).unwrap().is_none());
    control(project, &a, state).unwrap()
}

#[test]
fn observe_detaches_without_signalling_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "test").unwrap();
    let mut state = State::writer(dir.path(), Some(&p.binding())).unwrap();
    let owner = state.peer().unwrap();
    let instance = borrowed::inspect_process(std::process::id()).unwrap();
    let id = Project::new_id().unwrap();
    let a = json!({"request_id":id,"intent":{"kind":"observe","target":instance,"observations":[{"key":"rss","need":"snapshot","requirements":{"unit":"bytes"}}],"schedule":{"count":10,"interval_ms":500}}});
    state.reserve("measure", &a).unwrap();
    let client = Project::open(dir.path(), "test").unwrap();
    let worker = thread::spawn(move || observe(&p, &a, &owner).unwrap());
    let job = wait(&state, &id, "observing");
    assert_eq!(
        send(&client, &mut state, &job, "sample")["phase"],
        "sampled"
    );
    let detached = send(&client, &mut state, &job, "detach");
    assert_eq!(detached["status"], "terminal");
    let answer = worker.join().unwrap();
    assert!(answer["data"]["series_count"].as_u64().unwrap() >= 2);
    assert!(instance.same_instance(&borrowed::inspect_process(instance.pid).unwrap()));
}

#[test]
fn gate_release_sample_finish_and_cancel_stay_with_the_worker() {
    for action in ["finish", "cancel_ready", "cancel_running"] {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "test").unwrap();
        let mut state = State::writer(dir.path(), Some(&p.binding())).unwrap();
        let created = control(
            &p,
            &json!({"action":"create_run","request_id":Project::new_id().unwrap()}),
            &state,
        )
        .unwrap();
        let run = created["receipt"]["run"].clone();
        let owner = state.peer().unwrap();
        let id = Project::new_id().unwrap();
        let a = json!({"request_id":id,"intent":{"kind":"one_off","release":"manual","run":run}});
        state.reserve("measure", &a).unwrap();
        let client = Project::open(dir.path(), "test").unwrap();
        let workload = dir.path().join("work.py");
        std::fs::write(
            &workload,
            r#"from pathlib import Path
import time

def run(h):
    path = Path(__file__)
    path.with_suffix('.start').write_text('ran')
    deadline = time.monotonic() + 15
    while not path.with_suffix('.finish').exists():
        if time.monotonic() >= deadline:
            raise TimeoutError('finish signal missing')
        time.sleep(0.01)
    return 1
"#,
        )
        .unwrap();
        let executable = crate::sidecar::python::executable().canonicalize().unwrap();
        let plan = ProbePlan {
            context: None,
            workload: workload.clone(),
            executable,
            runtime: Runtime::Python,
            browser: None,
            xdebug_extension: None,
            profile: false,
        };
        let worker = thread::spawn(move || {
            probe(
                &p,
                &a,
                &owner,
                &plan,
                ProbeInput {
                    collector: None,
                    function: None,
                    input: "fixed".into(),
                    selectors: vec![],
                    verified: Default::default(),
                },
                a["intent"].clone(),
            )
            .unwrap()
        });
        let job = wait(&state, &id, "ready");
        assert_eq!(job["receipt"]["run"], run);
        assert!(!workload.with_extension("start").exists());
        assert_eq!(
            send(&client, &mut state, &job, "sample")["phase"],
            "sampled"
        );
        if action != "cancel_ready" {
            assert_eq!(
                send(&client, &mut state, &job, "release")["phase"],
                "released"
            );
        }
        if action == "cancel_running" {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !workload.with_extension("start").exists() {
                assert!(Instant::now() < deadline);
                thread::sleep(POLL);
            }
        }
        if action != "finish" {
            let result = send(&client, &mut state, &job, "cancel");
            let terminal = worker.join().unwrap();
            assert_eq!(terminal.state, "reconciled", "{terminal:?}");
            assert_eq!(
                workload.with_extension("start").exists(),
                action == "cancel_running"
            );
            let receipt = state
                .receipt(text(&result["receipt"], "request_id").unwrap())
                .unwrap()
                .unwrap();
            assert_eq!(receipt["data"]["cancelled"], true, "{receipt}");
        } else {
            assert_eq!(
                send(&client, &mut state, &job, "finish")["phase"],
                "finishing"
            );
            std::fs::write(workload.with_extension("finish"), "done").unwrap();
            let completed = worker.join().unwrap();
            assert_eq!(completed.state, "succeeded");
            let result = completed.result.unwrap();
            assert!(result["preparation"]["startup_ms"].is_u64(), "{result}");
            assert!(result["preparation"].get("collector_setup_ms").is_none());
            assert!(result["finalization_ms"].is_u64());
            assert!(workload.with_extension("start").exists());
        }
    }
}

#[test]
fn reject_invalid_control_and_observation_before_admission() {
    assert!(manual_release(&json!({"release":false})).is_err());
    let instance = borrowed::inspect_process(std::process::id()).unwrap();
    let mut i = json!({"kind":"observe","target":instance,"observations":[{"key":"rss","need":"snapshot","requirements":{"unit":"bytes"}}],"schedule":{"count":10,"interval_ms":500}});
    validate_observe(&i).unwrap();
    i["schedule"]["count"] = json!(0);
    assert!(validate_observe(&i).is_err());
    i["schedule"]["count"] = json!(250);
    assert!(validate_observe(&i).is_err());
    i["schedule"]["count"] = json!(1);
    i["observations"][0]["requirements"]["unit"] = json!("ns");
    assert!(validate_observe(&i).is_err());
    i["observations"][0]["need"] = json!("delta");
    assert!(validate_observe(&i).is_err());
    i["schedule"]["count"] = json!(2);
    validate_observe(&i).unwrap();
    i["target"]["start_identity"] = json!("");
    assert!(validate_observe(&i).is_err());
}

#[test]
fn losing_the_owner_requires_recovery_and_pinned_reconciliation() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Project::create(dir.path(), "test").unwrap();
    let client = Project::open(dir.path(), "test").unwrap();
    let mut state = State::writer(dir.path(), Some(&owner.binding())).unwrap();
    let id = Project::new_id().unwrap();
    state.reserve("measure", &json!({"request_id":id})).unwrap();
    let controller = Controller::new(owner.clone());
    let a = controller
        .submit_known(
            &id,
            RunIntent::Capture {
                run: new_run(&owner, &json!({})).unwrap(),
                arguments: json!({}),
            },
        )
        .unwrap();
    let launch = controller.dispatch(&a.outcome.request).unwrap();
    phase(&owner, &state, &launch, "ready", &["release", "cancel"]).unwrap();
    let job = state.receipt(&id).unwrap().unwrap();
    assert_eq!(
        job["control"]["arguments"]["project"],
        json!(owner.binding())
    );
    assert_eq!(job["next"]["arguments"]["lookup"]["request_id"], id);
    drop(controller);
    drop(owner);
    let reply = send(&client, &mut state, &job, "cancel");
    assert_eq!(reply["phase"], "unconfirmed");
    let recovered = send(&client, &mut state, &job, "recover");
    assert_eq!(recovered["status"], "uncertain");
    assert_eq!(state.receipt(&id).unwrap().unwrap()["status"], "uncertain");
    let reconcile = json!({"action":"reconcile","run":launch.run.id,"launch":id,"request_id":Project::new_id().unwrap(),
        "details":{"evidence":{"no_live_process":true},"generation":recovered["data"]["scope"]["generation"],
            "view":recovered["view"],"cleanup_complete":true}});
    assert_eq!(
        control(&client, &reconcile, &state).unwrap()["phase"],
        "succeeded"
    );
    assert_eq!(state.receipt(&id).unwrap().unwrap()["phase"], "reconciled");
}

#[test]
fn a_lost_detach_owner_leaves_two_independently_recoverable_effects() {
    for action in ["detach", "cancel"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let p = Project::create(root, "demo").unwrap();
        let binding = p.binding();
        let config = root.join("settings.json");
        std::fs::write(&config, json!({"data_root":root}).to_string()).unwrap();
        let call = |op, args| {
            crate::sidecar::Server::new(Some(config.clone()), Default::default())
                .unwrap()
                .request(op, args)
        };
        let mut state = State::writer(root, Some(&binding)).unwrap();
        let owner = Controller::new(p.clone());
        let launch = Project::new_id().unwrap();
        state
            .reserve("measure", &json!({"request_id":launch}))
            .unwrap();
        let attach = owner
            .submit_known(
                &launch,
                RunIntent::Attach {
                    run: new_run(&p, &json!({})).unwrap(),
                    arguments: json!({}),
                },
            )
            .unwrap()
            .outcome;
        let job = owner.dispatch(&attach.request).unwrap();
        phase(&p, &state, &job, "observing", &[action]).unwrap();
        let id = Project::new_id().unwrap();
        let command = json!({"project":binding,"request_id":id,"action":action,
            "run":job.run.id,"launch":launch,"wait_ms":0});
        let reply = call("control", command.clone());
        assert_eq!(reply["phase"], "unconfirmed", "{reply}");
        let stop = owner
            .submit_known(
                &id,
                RunIntent::Detach {
                    run: job.run.clone(),
                    attachment: job.request,
                    cancel: action == "cancel",
                },
            )
            .unwrap()
            .outcome;
        owner.dispatch(&stop.request).unwrap();
        drop((owner, p));

        for effect in [&launch, &id] {
            let recovered = call(
                "control",
                json!({"project":binding,"action":"recover",
                "run":job.run.id,"launch":effect,"request_id":Project::new_id().unwrap()}),
            );
            assert_eq!(recovered["phase"], "uncertain", "{recovered}");
            if effect == &id && action == "cancel" {
                // the worker's last acknowledgment can itself be uncertain.
                let prior = call(
                    "open",
                    json!({"project":binding,"lookup":{"request_id":id}}),
                );
                assert_eq!(prior["phase"], "uncertain", "{prior}");
                state.record(&id, &prior).unwrap();
            }
            let review = json!({"project":binding,"action":"reconcile","run":job.run.id,
                "launch":effect,"request_id":Project::new_id().unwrap(),"details":{
                    "generation":recovered["data"]["scope"]["generation"],"view":recovered["view"],
                    "evidence":{"observer":"gone"},"cleanup_complete":true}});
            let result = call("control", review.clone());
            assert_eq!(result["phase"], "succeeded", "{result}");
            assert_eq!(call("control", review), result);
            let lookup = call(
                "open",
                json!({"project":binding,"lookup":{"request_id":effect}}),
            );
            assert_eq!(lookup["phase"], "reconciled", "{lookup}");
        }
        let answer = call("control", command);
        assert_eq!(answer["phase"], "reconciled", "{action} {answer}");
        let report = Project::open_bound(root, &binding)
            .unwrap()
            .storage_report()
            .unwrap();
        assert_eq!(report.unresolved, 0);
        Project::retire(root, &binding, report.revision).unwrap();
    }
}

#[test]
fn queue_and_both_store_locks_share_one_control_deadline() {
    use crate::sidecar::Server;
    use rusqlite::Connection;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let p = Project::create(root, "test").unwrap();
    let config = root.join("settings.json");
    std::fs::write(&config, json!({"data_root":root}).to_string()).unwrap();
    let server = Server::new(Some(config), std::env::current_exe().unwrap()).unwrap();
    let mut state = State::writer(root, Some(&p.binding())).unwrap();
    let launch = Project::new_id().unwrap();
    state
        .reserve("measure", &json!({"request_id":launch}))
        .unwrap();
    let BeginObservation::Started(mut owner) = borrowed::begin(
        &p,
        p.binding(),
        launch.clone(),
        new_run(&p, &json!({})).unwrap(),
        borrowed::inspect_process(std::process::id()).unwrap(),
    )
    .unwrap() else {
        panic!("first observation must start")
    };
    let job = owner.attachment().clone();
    phase(&p, &state, &job, "observing", &["cancel"]).unwrap();
    let id = Project::new_id().unwrap();
    let mut a = json!({"project":p.binding(),"request_id":id,"action":"cancel","run":job.run.id,"launch":launch});
    let host = Connection::open(root.join("sidecar.sqlite")).unwrap();
    let project = Connection::open(p.directory().join("project.sqlite")).unwrap();
    host.execute_batch("BEGIN IMMEDIATE").unwrap();
    project.execute_batch("BEGIN IMMEDIATE").unwrap();

    // no admission if the caller runs out of time behind the host writer.
    a["wait_ms"] = json!(50);
    let before = Instant::now();
    let answer = server.request("control", a.clone());
    assert_eq!(answer["phase"], "unconfirmed", "{answer}");
    assert!(before.elapsed() < Duration::from_secs(1));
    assert!(state.receipt(&id).unwrap().is_none());
    assert!(state.get("command", &launch).unwrap().is_none());

    // the remaining time after transport queueing covers admission *and* acknowledgment.
    a.as_object_mut().unwrap().remove("wait_ms");
    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        host.execute_batch("ROLLBACK").unwrap();
    });
    let before = Instant::now();
    let answer = server.request_at("control", a.clone(), before - Duration::from_millis(1500));
    let elapsed = before.elapsed();
    release.join().unwrap();
    assert_eq!(answer["phase"], "unconfirmed", "{answer}");
    assert!(
        (Duration::from_millis(470)..Duration::from_millis(950)).contains(&elapsed),
        "{elapsed:?}"
    );
    assert_eq!(
        state.get("command", &launch).unwrap().unwrap()["request_id"],
        id
    );
    project.execute_batch("ROLLBACK").unwrap();

    // the owner consumed the signal. retry never requeues even if its acknowledgment is lost.
    state.remove("command", &launch).unwrap();
    a["wait_ms"] = json!(0);
    assert_eq!(server.request("control", a.clone())["phase"], "unconfirmed");
    assert!(state.get("command", &launch).unwrap().is_none());
    let done = owner.cancel(id.clone()).unwrap();
    let lock = Connection::open(root.join("sidecar.sqlite")).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let retried = server.request("control", a.clone());
    assert_eq!(retried["phase"], done.state, "{retried}");
    assert_eq!(retried["data"]["cancelled"], true);
    lock.execute_batch("ROLLBACK").unwrap();
    // a persisted pending acknowledgment can also outlive the final host write.
    state
        .record(
            &id,
            &json!({"status":"pending","phase":"cancelling","receipt":answer["receipt"]}),
        )
        .unwrap();
    assert_eq!(server.request("control", a.clone()), retried);
    let reopened = server.request(
        "open",
        json!({"project":p.binding(),"lookup":{"request_id":id}}),
    );
    assert_eq!(reopened["data"], retried["data"], "{reopened}");
    assert!(state.get("command", &launch).unwrap().is_none());

    // a distinct cancel after completion gets the actual prior outcome.
    a["request_id"] = json!(Project::new_id().unwrap());
    let late = server.request("control", a);
    assert_eq!(late["error"]["code"], "conflict", "{late}");
    assert_eq!(late["data"]["request"]["phase"], "reconciled");
}

#[test]
fn recovery_never_relabels_an_unrelated_host_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "test").unwrap();
    let mut state = State::writer(dir.path(), Some(&project.binding())).unwrap();
    let controller = Controller::new(project.clone());
    for (kind, intent) in [
        ("save", json!({"kind":"question","text":"why?"})),
        ("measure", json!({"kind":"method","case":"different"})),
        ("measure", json!({"kind":"observe","label":"different"})),
    ] {
        let id = Project::new_id().unwrap();
        let reserved = json!({"request_id":id,"intent":intent});
        state.reserve(kind, &reserved).unwrap();
        let prior = state.receipt(&id).unwrap().unwrap();
        // a direct submission sees no conflicting project effect for this key.
        let job = controller
            .submit_known(
                &id,
                RunIntent::Capture {
                    run: new_run(&project, &json!({})).unwrap(),
                    arguments: json!({"operation":"independent"}),
                },
            )
            .unwrap()
            .outcome;
        controller.dispatch(&job.request).unwrap();
        controller.interrupted(&job.request).unwrap();
        if intent["kind"] == "observe" {
            state
                .put(
                    "phase",
                    &id,
                    &json!({"run":"other","generation":job.generation}),
                )
                .unwrap();
        }
        let recovered = send(&project, &mut state, &response(&job), "recover");
        assert_eq!(recovered["status"], "uncertain", "{recovered}");
        assert_eq!(state.receipt(&id).unwrap().unwrap(), prior);
        let reconcile = json!({
            "action":"reconcile","run":job.run.id,"launch":id,"request_id":Project::new_id().unwrap(),
            "details":{"evidence":{"no_live_process":true},"generation":recovered["data"]["scope"]["generation"],
                "view":recovered["view"],"cleanup_complete":true}
        });
        assert_eq!(
            control(&project, &reconcile, &state).unwrap()["phase"],
            "succeeded"
        );
        assert_eq!(state.reserve(kind, &reserved).unwrap().unwrap(), prior);
    }
}

#[test]
fn a_failed_attachment_before_the_first_phase_survives_a_lost_host_reply() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let p = Project::create(root, "test").unwrap();
    let config = root.join("settings.json");
    std::fs::write(&config, json!({"data_root":root}).to_string()).unwrap();
    let mut state = State::writer(root, Some(&p.binding())).unwrap();
    let id = Project::new_id().unwrap();
    let mut target = borrowed::inspect_process(std::process::id()).unwrap();
    target.start_identity.push_str("-stale");
    let a = json!({"project":p.binding(),"request_id":id,"intent":{
        "kind":"observe","target":target,"observations":[{"key":"rss","need":"snapshot","requirements":{"unit":"bytes"}}],
        "schedule":{"count":1,"interval_ms":50}
    }});
    state.reserve("measure", &a).unwrap();
    state
        .record(
            &id,
            &json!({"status":"accepted","phase":"queued","receipt":{"request_id":id}}),
        )
        .unwrap();
    let file = std::fs::File::create(state.owner_path(&id).unwrap()).unwrap();
    file.lock().unwrap();
    let failed = observe(&p, &a, &state).unwrap();
    assert_eq!(failed["phase"], "failed", "{failed}");
    assert!(state.get("phase", &id).unwrap().is_none());
    // simulate losing the worker immediately before the final journal write.
    drop(file);
    let server = crate::sidecar::Server::new(Some(config), Default::default()).unwrap();
    let lookup = json!({"project":p.binding(),"lookup":{"request_id":id}});
    let found = server.request("open", lookup.clone());
    assert_eq!(found["receipt"], failed["receipt"], "{found}");
    assert_eq!(found["data"], failed["data"]);
    assert_eq!(found["observations"]["rss"]["coverage"], "unknown");
    assert_eq!(server.request("measure", a), found);
    state
        .put("submission", &id, &json!([0u8; 32].as_slice()))
        .unwrap();
    assert_eq!(server.request("open", lookup)["phase"], "owner_lost");
}

#[test]
fn lost_launch_reply_requires_a_matching_dispatch_before_showing_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let project = Project::create(root, "test").unwrap();
    let config = root.join("settings.json");
    std::fs::write(&config, json!({"data_root":root}).to_string()).unwrap();
    let mut state = State::writer(root, Some(&project.binding())).unwrap();
    let id = Project::new_id().unwrap();
    let a = json!({"project":project.binding(),"request_id":id,
        "intent":{"kind":"producer","producer":"fixture","digest":"f".repeat(64),"input":"baseline"}
    });
    state.reserve("measure", &a).unwrap();
    let controller = Controller::new(project.clone());
    let key = controller
        .submit_known(
            &id,
            RunIntent::Capture {
                run: new_run(&project, &json!({})).unwrap(),
                arguments: json!({"runtime":"Node"}),
            },
        )
        .unwrap()
        .outcome
        .request;
    let job = controller.dispatch(&key).unwrap();
    let owner = std::fs::File::create(state.owner_path(&id).unwrap()).unwrap();
    owner.lock().unwrap();
    phase(&project, &state, &job, "running", &["cancel"]).unwrap();
    let result = json!({"application_success":true});
    controller
        .complete(&key, job.generation, true, result.clone())
        .unwrap();
    project
        .record_output_check(
            &job.run,
            "actual",
            "digest",
            hunin_core::compare::CheckOutcome::Failed,
        )
        .unwrap();
    let server = crate::sidecar::Server::new(Some(config), Default::default()).unwrap();
    let lookup = json!({"project":project.binding(),"lookup":{"request_id":id}});
    assert_eq!(server.request("open", lookup.clone())["status"], "pending");
    drop(owner);
    let found = server.request("open", lookup.clone());
    assert_eq!(found["phase"], "succeeded", "{found}");
    assert_eq!(found["receipt"]["run"], job.run.id);
    assert_eq!(found["data"], result);
    assert_eq!(found["limits"]["host_receipt"], "unconfirmed");
    assert_eq!(found["checks"]["checks"]["digest"], "failed", "{found}");
    assert!(!crate::sidecar::trial_succeeded(&found), "{found}");
    assert_eq!(server.request("measure", a.clone()), found);
    // the missing producer exercises the worker's error path after dispatch.
    let execution = crate::sidecar::execution::Execution {
        config: &server.config,
        store: &Store::new(project.clone()),
        state: Some(&state),
    };
    assert_eq!(execution.run(&a).unwrap()["checks"], found["checks"]);
    let original = state.get("phase", &id).unwrap().unwrap();
    state
        .put(
            "phase",
            &id,
            &json!({"run":job.run.id,"generation":job.generation+1}),
        )
        .unwrap();
    assert_eq!(
        server.request("open", lookup.clone())["phase"],
        "owner_lost"
    );
    assert!(execution.run(&a).is_err());
    state.put("phase", &id, &original).unwrap();
    let recovered = send(&project, &mut state, &response(&job), "recover");
    assert_eq!(recovered["phase"], "succeeded", "{recovered}");
    let reopened = server.request("open", lookup);
    assert!(!crate::sidecar::trial_succeeded(&reopened), "{reopened}");
    assert_eq!(reopened["checks"], found["checks"]);
    assert_eq!(reopened["view"], found["view"]);
}
