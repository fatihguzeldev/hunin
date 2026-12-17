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
    assert!(state.reserve("hunin_control", &a).unwrap().is_none());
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
    state.reserve("hunin_measure", &a).unwrap();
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
        state.reserve("hunin_measure", &a).unwrap();
        let client = Project::open(dir.path(), "test").unwrap();
        let workload = dir.path().join("work.py");
        std::fs::write(&workload,"from pathlib import Path\nimport time\ndef run(h):\n    Path(__file__).with_suffix('.start').write_text('ran')\n    time.sleep(0.4)\n    return 1\n").unwrap();
        let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| {
                dir.join(if cfg!(windows) {
                    "python.exe"
                } else {
                    "python3"
                })
            })
            .find(|path| path.is_file())
            .unwrap()
            .canonicalize()
            .unwrap();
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
            assert_eq!(worker.join().unwrap().state, "succeeded");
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
