use super::*;
use hunin_app::measurements::Cancellation;
use hunin_core::control::{Controller, RequestOutcome};
use std::time::{Duration, Instant};

fn wait_for<T>(mut ready: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(45);
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < until, "worker did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn finished(reader: &Controller, key: &str) -> RequestOutcome {
    wait_for(|| {
        let out = reader.lookup_request(key).ok()?;
        matches!(
            out.state.as_str(),
            "succeeded" | "failed" | "reconciled" | "cancelled"
        )
        .then_some(out)
    })
}

#[test]
#[ignore = "owned native child launched by native_job"]
fn native_workload() {
    use std::io::Write;
    let mut log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open("starts")
        .unwrap();
    writeln!(log, "{}", std::process::id()).unwrap();
    drop(log);
    if Path::new("hold").exists() {
        std::thread::sleep(Duration::from_secs(30));
    }
    fs::write("finished", b"done").unwrap();
}

#[test]
fn native_job_reaps_before_confirming_control_and_never_relaunches() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = Store::new(Project::create(root, "native").unwrap());
    let project = store.project().binding();
    let other = Store::new(Project::open_bound(root, &project).unwrap());
    let reader = Controller::new(other.project().clone());
    let mut m = manifest();
    m["variables"] = json!([]);
    m["driver"] = json!({"kind":"native","name":"native","version":"1"});
    m["quantities"] = json!({"samples":{"population":"root process","boundary":"execution","source":"profile","schema":"native.sample","version":1,"where":{},"unit":"count","derive":"count"}});
    let def = register(&store, Origin::Direct(m));
    let exe = std::env::current_exe().unwrap();
    for (index, mode) in ["disconnect", "cancel", "timeout"].into_iter().enumerate() {
        let timeout = if mode == "timeout" { 1500 } else { 20000 };
        let plan = serde_json::from_value(json!({
            "language":"rust","executable":exe,"directory":root,"timeout_ms":timeout,
            "arguments":["--ignored","--exact","jobs::native_workload"]
        }))
        .unwrap();
        let binding = Binding::approve(
            &store,
            "host-a",
            &def,
            "canvas",
            Grant {
                plan: Plan::Native(plan),
                source_role: "profile".into(),
                protected_roots: vec![root.into(), exe.parent().unwrap().into()],
                inputs: Default::default(),
                conditions: Default::default(),
                effects: "write one start per invocation".into(),
            },
        )
        .unwrap();
        let h = host(&store, &project, std::slice::from_ref(&binding));
        if mode != "disconnect" {
            fs::write(root.join("hold"), b"").unwrap();
        }
        let key = id();
        let launch = || {
            h.background(root, key.clone(), invocation(&def, &binding))
                .unwrap()
        };
        let job = launch();
        let run = job.launch().run.clone();
        assert_eq!(job.launch().state, "accepted");
        if mode == "cancel" {
            let pid = wait_for(|| {
                let starts = fs::read_to_string(root.join("starts")).ok()?;
                starts.lines().nth(index)?.parse::<u32>().ok()
            });
            let instance = hunin_platforms::inspect_process(pid).unwrap();
            assert_eq!(launch().launch().run, run);
            let cancel = id();
            job.cancel(&other, cancel.clone(), Duration::ZERO).unwrap();
            let recorded = finished(&reader, &cancel);
            assert_eq!(recorded.state, "succeeded", "{recorded:?}");
            assert_eq!(recorded.result.as_ref().unwrap()["cleanup_pending"], false);
            assert!(
                !hunin_platforms::inspect_process(pid).is_ok_and(|p| p.same_instance(&instance))
            );
            let replay = job.cancel(&other, cancel, Duration::from_secs(2)).unwrap();
            assert!(matches!(replay,Cancellation::Recorded(out) if out.result == recorded.result));
        }
        drop(job);
        let out = finished(&reader, &key);
        assert_eq!(out.run, run);
        let report = out.result.unwrap();
        assert_eq!(report["cleanup_pending"], false, "{report}");
        assert_eq!(
            fs::read_dir(store.project().directory().join("tmp"))
                .unwrap()
                .count(),
            0
        );
        match mode {
            "disconnect" => {
                assert_eq!(report["application_success"], true, "{report}");
                fs::remove_file(root.join("finished")).unwrap();
            }
            "cancel" => {
                assert_eq!(out.state, "reconciled");
                assert_eq!(report["reconciliation"]["timed_out"], false);
            }
            _ => {
                assert_eq!(out.state, "failed");
                assert_eq!(report["timed_out"], true, "{report}");
                assert_eq!(report["collection_complete"], false);
            }
        }
        assert_eq!(launch().launch().run, run);
        assert!(!root.join("finished").exists());
        let starts = fs::read_to_string(root.join("starts")).unwrap();
        // On Windows ETW setup can consume the deadline before primary resume.
        if mode == "timeout" && cfg!(windows) {
            assert!((index..=index + 1).contains(&starts.lines().count()));
        } else {
            assert_eq!(starts.lines().count(), index + 1);
        }
    }
}
