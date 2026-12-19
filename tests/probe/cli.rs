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

    let out = Command::new(cli)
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

    let replay = call(&config, "measure", request);
    assert_eq!(replay["isError"], false, "{replay}");
    assert_eq!(replay["structuredContent"]["run"], result["run"]);
}

#[test]
fn idle_and_invalid_requests_create_no_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let missing = dir.path().join("missing");
    fs::write(&path,json!({"data_root":dir.path(),"project":"bound","probe":{"runtime":"node","executable":missing,"workload":missing}}).to_string()).unwrap();
    let prepared = call(&path, "prepare", json!({}))["structuredContent"].clone();
    assert_eq!(prepared["request_id"].as_str().unwrap().len(), 32);
    let mut req =
        json!({"project":prepared["project"],"request_id":prepared["request_id"],"input":"x"});
    req["workload"] = json!("not allowed");
    assert_eq!(call(&path, "measure", req.clone())["isError"], true);
    req.as_object_mut().unwrap().remove("workload");
    req["project"]["store_id"] = json!("00000000000000000000000000000000");
    assert_eq!(call(&path, "measure", req)["isError"], true);
    assert_eq!(
        call(&path, "runs", json!({}))["structuredContent"]["items"],
        json!([])
    );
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
    fs::write(&config,json!({"data_root":dir.path(),"project":"sdk","probe":{"runtime":"node","executable":node,"workload":workload}}).to_string()).unwrap();
    let prepare = || {
        let r = call(&config, "prepare", json!({}))["structuredContent"].clone();
        json!({"project":r["project"],"request_id":r["request_id"],"input":"test"})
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
    let r = call(&config, "measure", req.clone());
    assert_eq!(r["isError"], false, "{r}");
    let result = &r["structuredContent"];
    assert_eq!(result["report"]["output"], json!({"ok":true}));
    assert_eq!(result["report"]["events"], 73);
    assert_eq!(result["events"][1]["measurement"]["value"], 70);
    let run = &result["run"];
    assert_ne!(run, &req["request_id"]);
    fs::remove_file(&workload).unwrap();
    assert_eq!(call(&config, "measure", req.clone()), r);
    let recovered = call(
        &config,
        "request",
        json!({"request_id":req["request_id"],"project":req["project"]}),
    );
    assert_eq!(recovered, r);
    let mut conflict = req;
    conflict["input"] = json!("different");
    assert_eq!(call(&config, "measure", conflict)["isError"], true);
    let first = call(&config, "measurements", json!({"run":run,"name":"image"}));
    let page = &first["structuredContent"];
    assert_eq!(page["events"][0]["measurement"]["value"], 4096);
    let next = call(
        &config,
        "measurements",
        json!({"run":run,"name":"image","cursor":page["next"]}),
    );
    assert_eq!(
        page["events"].as_array().unwrap().len()
            + next["structuredContent"]["events"]
                .as_array()
                .unwrap()
                .len(),
        70
    );
    assert!(next["structuredContent"]["next"].is_null());
    assert_eq!(
        call(&config, "runs", json!({}))["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    fs::write(
        &workload,
        "export function run(h: any) {for(let i=0;i<1025;i++)h.mark('event')}",
    )
    .unwrap();
    let lost = call(&config, "measure", prepare());
    assert_eq!(lost["isError"], true);
    assert_eq!(lost["structuredContent"]["report"]["dropped"], 1, "{lost}");
    assert_eq!(lost["structuredContent"]["collection_complete"], false);
    assert_eq!(lost["structuredContent"]["application_success"], true);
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
    fs::write(
        &config,
        json!({"data_root":tmp.path(),"project":"async","probe":{
            "language":"rust","executable":binary,"directory":tmp.path()
        }})
        .to_string(),
    )
    .unwrap();
    let prepared = call(&config, "prepare", json!({}))["structuredContent"].clone();
    let request = json!({"project":prepared["project"],"request_id":prepared["request_id"]});
    let mut args = request.clone();
    args["wait_for_profile"] = json!(false);
    args["input"] = json!("one");
    let first = call(&config, "measure", args.clone())["structuredContent"].clone();
    assert_eq!(first["exit_code"], 0, "{first}");
    assert_eq!(first["profile_pending"], true);
    assert_eq!(first["state"], "dispatched");
    // each call creates a new host. shutdown must join the previous import.
    let completed = call(&config, "request", request);
    let report = &completed["structuredContent"];
    assert_eq!(report["run"], first["run"]);
    assert_eq!(report["exit_code"], 0);
    assert_eq!(report["profile_pending"], false);
    // a denied perf or etw session must still retain the same exit result.
    assert!(
        report["source"].is_string()
            || report["warnings"].as_array().is_some_and(|v| !v.is_empty()),
        "{report}"
    );
    assert_eq!(completed, call(&config, "measure", args));
    assert_eq!(
        fs::read_to_string(tmp.path().join("executions")).unwrap(),
        "one\n"
    );
}
