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
    let Submission::Accepted(a) = controller
        .submit(RunRequest {
            project: owner.binding(),
            request_id: Some(id.clone()),
            intent: RunIntent::Capture {
                run: new_run(&owner, &json!({})).unwrap(),
                arguments: json!({}),
            },
        })
        .unwrap()
    else {
        unreachable!()
    };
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
