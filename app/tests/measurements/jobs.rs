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
    if !Path::new("native-job-fixture").exists() {
        return;
    }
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
    fs::write(root.join("native-job-fixture"), b"").unwrap();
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

use hunin_app::{
    knowledge::artifact::{Import, Retention},
    measurements::Decoder,
};
use hunin_core::records::{FieldSchema, FieldType, Record, RecordSchema};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static CALLS: AtomicUsize = AtomicUsize::new(0);
static RELEASE: AtomicBool = AtomicBool::new(false);

fn import_binding(store: &Store) -> (Binding, Value) {
    let mut m = manifest();
    let sha = digest(b"reports");
    m["variables"] = json!([]);
    m["driver"] = json!({"kind":"import","name":"reports","version":"1","sha256":sha});
    m["quantities"] = json!({"records":{"population":"reports","boundary":"input","source":"parsed","schema":"report","version":1,"where":{},"unit":"count","derive":"count"}});
    let def = register(store, Origin::Direct(m));
    let decoder = Decoder {
        sha256: sha,
        format: "reports".into(),
        schemas: vec![RecordSchema {
            name: "report".into(),
            version: 1,
            description: "reported entries".into(),
            fields: [(
                "ok".into(),
                FieldSchema {
                    kind: FieldType::Boolean,
                    required: false,
                    meaning: "entry validity".into(),
                    unit: None,
                },
            )]
            .into(),
        }],
        decode: |bytes| {
            CALLS.fetch_add(1, Ordering::SeqCst);
            match bytes {
                b"block" => wait_for(|| RELEASE.load(Ordering::Acquire).then_some(())),
                b"crash" => std::process::exit(73),
                b"invalid" => {
                    return Ok(vec![Record {
                        id: String::new(),
                        schema: "report".into(),
                        schema_version: 1,
                        subject: "operation".into(),
                        time: None,
                        function: None,
                        location: None,
                        operation: None,
                        payload: json!({}),
                    }]);
                }
                _ => (),
            }
            Ok(vec![])
        },
    };
    let binding = Binding::approve(
        store,
        "host-a",
        &def,
        "canvas",
        Grant {
            plan: Plan::Import(decoder),
            source_role: "parsed".into(),
            protected_roots: vec![],
            inputs: Default::default(),
            conditions: Default::default(),
            effects: "decode in memory".into(),
        },
    )
    .unwrap();
    (binding, def)
}

fn retain(store: &Store, bytes: &[u8]) -> Value {
    reference(
        &Import::new(bytes, "reports", Retention::Retained)
            .retain(store, &store.project().binding(), &id(), || Ok(bytes))
            .unwrap(),
    )
}

#[test]
fn import_job_requires_the_exact_artifact_and_waits_for_the_decoder() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = Store::new(Project::create(root, "import").unwrap());
    let project = store.project().binding();
    let reader = Controller::new(Project::open_bound(root, &project).unwrap());
    let (binding, def) = import_binding(&store);
    let wrong = retain(&store, b"other");
    for (i, input) in [b"ok".as_slice(), b"block", b"invalid"]
        .into_iter()
        .enumerate()
    {
        let artifact = retain(&store, input);
        let request = || Invocation {
            artifact: Some(artifact.clone()),
            ..invocation(&def, &binding)
        };
        let h = host(&store, &project, std::slice::from_ref(&binding));
        let key = id();
        assert!(
            Host {
                artifact: Some(&wrong),
                ..h
            }
            .background(root, key.clone(), request())
            .is_err()
        );
        assert!(reader.lookup_request(&key).is_err());
        let h = Host {
            artifact: Some(&artifact),
            ..h
        };
        let job = h.background(root, key.clone(), request()).unwrap();
        let run = job.launch().run.clone();
        assert_eq!(
            job.launch().arguments["measurement"]["effects"]["timeout_ms"],
            60000
        );
        if input == b"block" {
            wait_for(|| (CALLS.load(Ordering::SeqCst) > i).then_some(()));
            let stop = id();
            let status = job
                .cancel(&store, stop.clone(), Duration::from_millis(300))
                .unwrap();
            assert!(matches!(
                status,
                Cancellation::Pending | Cancellation::Unconfirmed
            ));
            wait_for(|| {
                reader
                    .lookup_request(&stop)
                    .ok()
                    .filter(|r| r.state == "dispatched")
            });
            let pending = reader.lookup_request(&key).unwrap();
            assert_eq!(pending.state, "uncertain");
            assert_eq!(pending.result.unwrap()["cleanup_pending"], true);
            assert!(job.cancel(&store, id(), Duration::from_secs(2)).is_err());
            RELEASE.store(true, Ordering::Release);
            assert_eq!(finished(&reader, &stop).state, "succeeded");
        }
        drop(job);
        let out = finished(&reader, &key);
        let report = out.result.unwrap();
        assert_eq!(report["cleanup_pending"], false);
        let sources = store
            .project()
            .sources(&run, Default::default(), None)
            .unwrap()
            .items;
        match input {
            b"block" => {
                assert_eq!(out.state, "reconciled");
                assert!(sources.is_empty());
            }
            b"ok" => {
                assert_eq!(out.state, "succeeded", "{report}");
                assert_eq!(report["artifact"], artifact);
                assert!(sources[0].closed);
            }
            _ => {
                assert_eq!(out.state, "failed");
                assert!(sources[0].closed);
            }
        }
        let replay = host(&store, &project, &[])
            .background(root, key.clone(), request())
            .unwrap();
        assert_eq!(replay.launch().run, run);
        assert!(h.invoke(&key, &request()).is_err());
        assert_eq!(CALLS.load(Ordering::SeqCst), i + 1);
    }
}

#[test]
fn lost_import_owner_recovers_uncertain_without_replaying_the_decoder() {
    if let Some(dir) = std::env::var_os("HUNIN_CRASH_IMPORT") {
        let root = Path::new(&dir);
        let store = Store::new(Project::create(root, "lost").unwrap());
        let project = store.project().binding();
        let (binding, def) = import_binding(&store);
        let artifact = retain(&store, b"crash");
        let h = Host {
            artifact: Some(&artifact),
            ..host(&store, &project, std::slice::from_ref(&binding))
        };
        let mut request = invocation(&def, &binding);
        request.artifact = Some(artifact.clone());
        h.background(root, id(), request).unwrap();
        std::thread::sleep(Duration::from_secs(10));
        panic!("decoder did not run");
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "jobs::lost_import_owner_recovers_uncertain_without_replaying_the_decoder",
        ])
        .env("HUNIN_CRASH_IMPORT", root)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    let store = Store::new(Project::open(root, "lost").unwrap());
    let project = store.project().binding();
    let runs = store.project().all_runs(Default::default(), None).unwrap();
    let run = &runs.items[0].reference;
    let out = Controller::new(store.project().clone())
        .launch_for_run(run)
        .unwrap();
    assert_eq!(out.state, "uncertain");
    assert_eq!(out.result.as_ref().unwrap()["cleanup_pending"], true);
    let intent = &out.arguments["measurement"]["intent"];
    let request = Invocation {
        definition: intent["definition"].clone(),
        case: "canvas".into(),
        binding_revision: intent["binding_revision"].as_str().unwrap().into(),
        investigation: serde_json::from_value(intent["investigation"].clone()).unwrap(),
        artifact: Some(intent["artifact"].clone()),
    };
    let replay = host(&store, &project, &[])
        .background(root, out.request.id, request)
        .unwrap();
    assert_eq!(&replay.launch().run, run);
    assert_eq!(replay.launch().result, out.result);
}
