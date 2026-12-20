use super::*;

#[test]
fn cli_run_emits_a_replayable_measurement_for_an_sdk_probe() {
    let dir = tempfile::tempdir().unwrap();
    let cli = env!("CARGO_BIN_EXE_hunin");
    let work = dir.path().join("work");
    let created = Command::new(cli)
        .args(["sdk", "python"])
        .arg(&work)
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    #[cfg(target_os = "linux")]
    let config = {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        dir.path().join(OsStr::from_bytes(b"config-\xff.json"))
    };
    #[cfg(not(target_os = "linux"))]
    let config = dir.path().join("probe config.json");
    let host = json!({
        "data_root":dir.path(), "project":"cli",
        "probe":{"runtime":"python", "executable":python::executable(), "workload":work.join("probe.py")}
    });
    fs::write(&config, host.to_string()).unwrap();

    let rejected = Command::new(cli)
        .args(["-p", "other", "run"])
        .arg(&config)
        .arg("image")
        .output()
        .unwrap();
    assert!(!rejected.status.success(), "{rejected:?}");
    let other = dir.path().join("other.json");
    fs::write(
        &other,
        json!({"data_root":dir.path(), "project":"other"}).to_string(),
    )
    .unwrap();
    let rejected = Command::new(cli)
        .arg("--config")
        .arg(other)
        .arg("run")
        .arg(&config)
        .arg("image")
        .output()
        .unwrap();
    assert!(!rejected.status.success(), "{rejected:?}");
    assert!(!dir.path().join("projects").exists());

    let out = Command::new(cli)
        .args(["-p", "cli"])
        .arg("run")
        .arg(&config)
        .arg("image")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let request: Value = serde_json::from_slice(&out.stderr).unwrap();
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(request["input"], "image");
    assert_eq!(result["state"], "succeeded");
    assert_eq!(result["request_id"], request["request_id"]);
    assert_eq!(result["events"][0]["measurement"]["value"], 4096);

    let key = request["request_id"].as_str().unwrap();
    let settings = dir.path().join("host.json");
    producer::fixture(&settings, dir.path(), "cli", host["probe"].clone());
    let create = |id: &str| {
        Command::new(cli)
            .arg("--config")
            .arg(&settings)
            .args(["--json", "--request-id", id, "request", "create-run"])
            .output()
            .unwrap()
    };
    let rejected = create(key);
    let conflict: Value = serde_json::from_slice(&rejected.stdout).unwrap();
    assert_eq!(conflict["error"]["code"], "conflict", "{conflict}");
    for id in [key, &key[..10]] {
        let output = Command::new(cli)
            .arg("--config")
            .arg(&settings)
            .args(["-p", "cli", "--json", "status", id])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let status: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(status["receipt"]["run"], result["run"], "{status}");
        assert_eq!(status["phase"], "succeeded", "{status}");
    }
    let mut changed = request.clone();
    changed["input"] = json!("other");
    assert_eq!(measure(&settings, changed)["error"]["code"], "conflict");
    let replay = measure(&settings, request.clone());
    assert_eq!(replay["status"], "complete", "{replay}");
    assert_eq!(replay["data"]["run"], result["run"]);
    let other = hunin_core::project::Project::new_id().unwrap();
    let reserved = create(&other);
    assert!(reserved.status.success(), "{reserved:?}");
    let rejected = Command::new(cli)
        .args(["--request-id", &other, "run"])
        .arg(&config)
        .arg("image")
        .output()
        .unwrap();
    assert!(!rejected.status.success(), "{rejected:?}");
    fs::remove_file(work.join("probe.py")).unwrap();
    let retried = Command::new(cli)
        .args(["--request-id", key, "run"])
        .arg(&config)
        .arg("image")
        .output()
        .unwrap();
    assert!(retried.status.success(), "{retried:?}");
    let prior: Value = serde_json::from_slice(&retried.stdout).unwrap();
    assert_eq!(prior["run"], result["run"]);
}

#[test]
fn direct_context_replay_uses_the_original_proof_after_checkout_removal() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("checkout");
    fs::create_dir(&root).unwrap();
    let script = tmp.path().join("probe.py");
    fs::write(root.join("photo"), "123").unwrap();
    fs::write(
        &script,
        "def run(h):\n    h.measure('size', len(open('photo').read()), 'bytes')\n    return True\n",
    )
    .unwrap();
    let config = tmp.path().join("settings.json");
    let mut host = json!({"data_root":tmp.path(),"project":"example",
        "probe":{"runtime":"python","workload":script,"executable":python::executable(),
                 "context":{"root":root,"inputs":[root.join("photo")]}}});
    fs::write(&config, host.to_string()).unwrap();
    let key = hunin_core::project::Project::new_id().unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_hunin"))
            .args(["--request-id", &key, "run"])
            .arg(&config)
            .arg("image")
            .output()
            .unwrap()
    };
    let first = run();
    assert!(first.status.success(), "{first:?}");
    let result: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(result["events"][0]["measurement"]["value"], 3, "{result}");
    fs::remove_dir_all(&root).unwrap();
    let replay = run();
    assert!(replay.status.success(), "{replay:?}");
    let again: Value = serde_json::from_slice(&replay.stdout).unwrap();
    assert_eq!(again["run"], result["run"]);
    host["probe"]["workload"] = json!(tmp.path().join("other.py"));
    fs::write(&config, host.to_string()).unwrap();
    assert!(!run().status.success());
}

#[test]
fn idle_and_invalid_requests_create_no_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let missing = dir.path().join("missing");
    producer::fixture(
        &path,
        dir.path(),
        "bound",
        json!({"runtime":"node","executable":missing,"workload":missing}),
    );
    let prepared = discover(&path);
    assert_eq!(prepared["request_id"].as_str().unwrap().len(), 32);
    assert_eq!(prepared["missing"], json!(["producer inputs"]));
    assert!(prepared.get("digest").is_none());
    let mut req =
        json!({"project":prepared["project"],"request_id":prepared["request_id"],"input":"x"});
    req["workload"] = json!("not allowed");
    assert_eq!(measure(&path, req.clone())["status"], "error");
    req.as_object_mut().unwrap().remove("workload");
    req["project"]["store_id"] = json!("00000000000000000000000000000000");
    assert_eq!(measure(&path, req)["status"], "error");
    assert_eq!(runs(&path)["data"]["items"], json!([]));
}

#[test]
#[ignore = "requires HUNIN_NODE with TypeScript type stripping"]
fn typescript_probe_replay_pagination_and_loss() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let workload = dir.path().join("my probe.mts");
    let node = std::env::var("HUNIN_NODE").unwrap();
    let app = dir.path().join("target.mjs");
    fs::write(&app, "export const bytes = new Uint8Array(4096)").unwrap();
    producer::fixture(
        &config,
        dir.path(),
        "sdk",
        json!({"runtime":"node","executable":node,"workload":workload}),
    );
    let prepare = || {
        let r = discover(&config);
        json!({"project":r["project"],"request_id":r["request_id"],"input":"test","digest":r["digest"]})
    };
    fs::write(
        &workload,
        r#"
        import { bytes } from "./target.mjs"
        export async function run(h: any) {
            console.log('HUNIN_WORK_COMPLETE')
            const end = h.span("process")
            h.mark("start")
            for(let i=0;i<70;i++) { h.counter("items"); h.measure("image",bytes.length,"bytes") }
            end()
            return {ok:true}
        }
    "#,
    )
    .unwrap();
    let req = prepare();
    let r = measure(&config, req.clone());
    assert_eq!(r["status"], "complete", "{r}");
    let result = &r["data"];
    assert_eq!(result["report"]["output"], json!({"ok":true}));
    assert_eq!(result["report"]["events"], 73);
    assert_eq!(result["events"][1]["measurement"]["value"], 70);
    let run = &result["run"];
    assert_ne!(run, &req["request_id"]);
    fs::remove_file(&workload).unwrap();
    assert_eq!(measure(&config, req.clone()), r);
    let recovered = recover(
        &config,
        json!({"request_id":req["request_id"],"project":req["project"]}),
    );
    assert_eq!(recovered, r);
    let mut conflict = req;
    conflict["input"] = json!("different");
    assert_eq!(measure(&config, conflict)["status"], "error");
    let first = open(&config, "measurements", json!({"run":run,"name":"image"}));
    let page = &first["data"];
    assert_eq!(page["events"][0]["measurement"]["value"], 4096);
    let next = open(
        &config,
        "measurements",
        json!({"run":run,"name":"image","cursor":page["next"]}),
    );
    assert_eq!(
        page["events"].as_array().unwrap().len() + next["data"]["events"].as_array().unwrap().len(),
        70
    );
    assert!(next["data"]["next"].is_null());
    assert_eq!(runs(&config)["data"]["items"].as_array().unwrap().len(), 1);

    fs::write(
        &workload,
        "export function run(h: any) {for(let i=0;i<1025;i++)h.mark('event')}",
    )
    .unwrap();
    let lost = measure(&config, prepare());
    assert_eq!(lost["status"], "complete");
    assert_eq!(lost["data"]["report"]["dropped"], 1, "{lost}");
    assert_eq!(lost["data"]["collection_complete"], false);
    assert_eq!(lost["data"]["application_success"], true);
    assert!(!dir.path().join("node_modules").exists());
}

#[test]
fn early_exit_reply_survives_disconnect_and_finalizes_once() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.json");
    let file = tmp.path().join("command.rs");
    let binary = tmp
        .path()
        .join("command")
        .with_extension(std::env::consts::EXE_EXTENSION);
    fs::write(
        &file,
        r#"
        use std::{fs::OpenOptions, io::Write};
        fn main() {
            let mut file = OpenOptions::new().create(true).append(true).open("executions").unwrap();
            writeln!(file, "one").unwrap();
            let start = std::time::Instant::now();
            while start.elapsed().as_millis() < 150 {
                std::hint::spin_loop();
            }
        }
    "#,
    )
    .unwrap();
    assert!(
        Command::new("rustc")
            .arg("-O")
            .arg(&file)
            .arg("-o")
            .arg(&binary)
            .status()
            .unwrap()
            .success()
    );
    let native = json!({"language":"rust","executable":binary,"directory":tmp.path()});
    producer::fixture(&config, tmp.path(), "async", native.clone());
    let prepared = discover(&config);
    let request = json!({"project":prepared["project"],"request_id":prepared["request_id"]});
    let mut args = request.clone();
    args["input"] = json!("one");
    let first = producer::start(&config, args.clone());
    assert!(
        matches!(
            first["status"].as_str(),
            Some("accepted" | "pending" | "terminal")
        ),
        "{first}"
    );
    if first["phase"] == "finalizing" {
        assert_eq!(first["data"]["exit_code"], 0);
        assert_eq!(first["data"]["profile_pending"], true);
        assert_eq!(first["data"]["state"], "dispatched");
    }
    let completed = recover(&config, request);
    let report = &completed["data"];
    assert_eq!(report["request_id"], args["request_id"]);
    if let Some(run) = first["receipt"].get("run") {
        assert_eq!(&report["run"], run);
    }
    assert_eq!(report["exit_code"], 0);
    assert_eq!(report["profile_pending"], false);
    // a denied perf or etw session must still retain the same exit result.
    assert!(
        report["source"].is_string()
            || report["warnings"].as_array().is_some_and(|v| !v.is_empty()),
        "{report}"
    );
    assert_eq!(completed, measure(&config, args.clone()));
    let path = tmp.path().join("single.json");
    fs::write(
        &path,
        json!({"data_root":tmp.path(),"project":"async","probe":native}).to_string(),
    )
    .unwrap();
    let retry = |input: &str| {
        Command::new(env!("CARGO_BIN_EXE_hunin"))
            .arg("run")
            .arg(&path)
            .arg(input)
            .arg("--request-id")
            .arg(args["request_id"].as_str().unwrap())
            .output()
            .unwrap()
    };
    let rejected = retry("another input");
    assert!(!rejected.status.success(), "{rejected:?}");
    fs::remove_file(&binary).unwrap();
    let replay = retry("one");
    // collection may be incomplete on a host without profiling permission.
    let body: Value =
        serde_json::from_slice(&replay.stdout).unwrap_or_else(|_| panic!("{replay:?}"));
    assert_eq!(body["run"], report["run"]);
    assert_eq!(body["exit_code"], 0);
    assert_eq!(
        fs::read_to_string(tmp.path().join("executions")).unwrap(),
        "one\n"
    );
}
