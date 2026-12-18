mod python;
mod stdio;

use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn call(config: &Path, name: &str, args: Value) -> Value {
    let mut cmd = stdio::cli();
    cmd.arg(config);
    stdio::call(cmd, name, &args)
}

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
#[ignore = "requires HUNIN_NODE with TypeScript type stripping"]
fn node_profile_and_project_measurements_share_one_capture() {
    profile_with_measurement("node", "HUNIN_NODE", "typescript", "probe.mts", "v8.sample");
}

#[test]
#[ignore = "requires HUNIN_PYTHON"]
fn python_profile_and_project_measurements_share_one_capture() {
    profile_with_measurement(
        "python",
        "HUNIN_PYTHON",
        "python",
        "probe.py",
        "python.cprofile-function",
    );
}

fn profile_with_measurement(runtime: &str, env: &str, language: &str, file: &str, schema: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let probe = dir.path().join(runtime);
    hunin_runtimes::sdk::scaffold(language, &probe).unwrap();
    let config = json!({
        "data_root": dir.path(),
        "project": "test",
        "probe": {
            "runtime": runtime,
            "profile": true,
            "executable": std::env::var(env).unwrap(),
            "workload": probe.join(file)
        }
    });
    fs::write(&path, config.to_string()).unwrap();
    let key = call(&path, "prepare", json!({}))["structuredContent"].clone();
    let result = call(
        &path,
        "measure",
        json!({"project":key["project"],"request_id":key["request_id"],"input":"image","function":"never_called_by_probe"}),
    );
    assert_eq!(result["isError"], false, "{result}");
    let data = &result["structuredContent"];
    assert_eq!(data["events"][0]["measurement"]["value"], 4096);
    assert_eq!(data["collection_complete"], true);
    let quality = &data["evidence_quality"];
    assert_eq!(quality["schema"], schema);
    assert_eq!(quality["status"], "target_not_observed", "{data}");
    assert_eq!(quality["matches"], 0);
    let sources = call(&path, "sources", json!({"run":data["run"]}));
    assert!(
        sources["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len()
            >= 2
    );
    let records = call(
        &path,
        "records",
        json!({"run":data["run"],"source":data["source"],"schema":schema}),
    );
    assert_eq!(records["isError"], false, "{records}");
    assert!(
        !records["structuredContent"]["records"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn native_launch_persists_hot_frames_and_never_replays_after_exit() {
    let area = tempfile::tempdir().unwrap();
    let source = area.path().join("work.c");
    let exe = area.path().join("existing binary");
    let config = area.path().join("native.json");
    fs::write(
        &source,
        r#"
        #include <stdio.h>
        #include <string.h>
        __attribute__((noinline)) unsigned long calculate(unsigned long x) {
          for (unsigned i=0;i<150000000;i++){
            x=x*1664525+1013904223;
            __asm__ volatile("" : "+r"(x));
          }
          return x;
        }
        int main(int argc,char** argv){
          if(argc!=2 || strcmp(argv[1],"host argument"))return 3;
          FILE *f=fopen("calls","a");
          fprintf(f,"once\n");
          fclose(f);
          puts("not a protocol message");
          return calculate(2)==0?2:17;
        }
    "#,
    )
    .unwrap();
    assert!(
        Command::new("cc")
            .args(["-g", "-O2"])
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap()
            .success()
    );
    fs::write(
        &config,
        json!({"data_root":area.path(),"project":"real","probe":{
            "language":"c","executable":exe,"directory":area.path(),"arguments":["host argument"]
        }})
        .to_string(),
    )
    .unwrap();
    let prepared = call(&config, "prepare", json!({}))["structuredContent"].clone();
    assert!(prepared["probe"].get("arguments").is_none());
    let request = json!({"project":prepared["project"],"request_id":prepared["request_id"]});
    let mut args = request.clone();
    args["input"] = json!("label");
    args["arguments"] = json!(["ignored"]);
    assert_eq!(call(&config, "measure", args.clone())["isError"], true);
    args.as_object_mut().unwrap().remove("arguments");
    let measured = call(&config, "measure", args.clone());
    let result = &measured["structuredContent"];
    assert_eq!(result["exit_code"], 17, "{result}");
    assert_eq!(result["application_success"], false);
    // the last scan may race process exit. check the report against the
    // stored scan count instead of requiring a particular exit schedule.
    let capture = call(
        &config,
        "records",
        json!({"run":result["run"],"source":result["source"],"schema":"native.capture"}),
    );
    let metadata = &capture["structuredContent"]["records"][0]["record"]["payload"]["metadata"];
    let missed = metadata["incomplete_scans"].as_u64().unwrap();
    assert!(missed < metadata["scans"].as_u64().unwrap());
    assert_eq!(result["collection_complete"], missed == 0, "{result}");
    assert_eq!(
        result["warnings"].as_array().unwrap().len(),
        usize::from(missed != 0),
        "{result}"
    );
    assert_eq!(measured["isError"], true);
    fs::remove_file(exe).unwrap();
    assert_eq!(call(&config, "measure", args), measured);
    assert_eq!(call(&config, "request", request), measured);
    assert_eq!(
        fs::read_to_string(area.path().join("calls")).unwrap(),
        "once\n"
    );
    let frames = call(
        &config,
        "records",
        json!({"run":result["run"],"source":result["source"],"schema":"native.frame"}),
    );
    assert!(
        frames.to_string().contains("calculate"),
        "{}",
        frames.to_string().chars().take(400).collect::<String>()
    );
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

#[test]
fn collector_selection_is_bounded_by_the_configured_runtime_before_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let path = dir.path().join("unavailable");
    fs::write(&config,json!({"data_root":dir.path(),"project":"options","probe":{"runtime":"ruby","executable":path,"workload":path}}).to_string()).unwrap();
    let prepared = call(&config, "prepare", json!({}))["structuredContent"].clone();
    assert_eq!(prepared["default_collector"], "metrics");
    let modes: Vec<_> = prepared["collectors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["collector"])
        .collect();
    assert_eq!(json!(modes), json!(["metrics", "wall", "events"]));
    for (collector, function) in [
        ("calls", None),
        ("metrics", Some("run")),
        ("events", Some(" ")),
        ("monitor", Some("run")),
        ("bad", None),
    ] {
        let args = json!({"project":prepared["project"],"request_id":prepared["request_id"],"input":"x","collector":collector,"function":function});
        assert_eq!(call(&config, "measure", args)["isError"], true);
    }
    assert_eq!(
        call(&config, "runs", json!({}))["structuredContent"]["items"],
        json!([])
    );
}

const PYTHON_WORK: &str = r#"import time

def fold():
    time.sleep(0.15)

def run(h):
    fold()
    h.measure('rows', 1, 'rows')
    return 42
"#;

#[test]
#[ignore = "requires HUNIN_PYTHON"]
fn python_collector_selection_and_replay() {
    collector_replay(
        "python",
        "HUNIN_PYTHON",
        "work.py",
        PYTHON_WORK,
        ["wall", "calls"],
    );
}

#[test]
#[ignore = "requires HUNIN_PYPY"]
fn pypy_collector_selection_and_replay() {
    collector_replay(
        "pypy",
        "HUNIN_PYPY",
        "work.py",
        PYTHON_WORK,
        ["wall", "calls"],
    );
}

#[test]
#[ignore = "requires HUNIN_RUBY"]
fn ruby_collector_selection_and_replay() {
    let ruby = r#"def fold
  sleep 0.15
end

def run(h)
  fold
  h.measure('rows', 1, 'rows')
  42
end
"#;
    collector_replay("ruby", "HUNIN_RUBY", "work.rb", ruby, ["wall", "events"]);
}

#[test]
#[ignore = "requires HUNIN_PHP and HUNIN_XDEBUG"]
fn php_collector_selection_and_replay() {
    let php = r#"<?php
function fold() { return 42; }

function run($h) {
    $h->measure('rows', 1, 'rows');
    return fold();
}
"#;
    collector_replay("php", "HUNIN_PHP", "work.php", php, ["monitor", "costs"]);
}

fn collector_replay(runtime: &str, exe: &str, file: &str, code: &str, modes: [&str; 2]) {
    let dir = tempfile::tempdir().unwrap();
    let workload = dir.path().join(file);
    let config = dir.path().join("config.json");
    let mut plan =
        json!({"runtime":runtime,"executable":std::env::var(exe).unwrap(),"workload":workload});
    if runtime == "php" {
        plan["xdebug_extension"] = json!(std::env::var("HUNIN_XDEBUG").unwrap());
    }
    fs::write(
        &config,
        json!({"data_root":dir.path(),"project":"options","probe":plan}).to_string(),
    )
    .unwrap();
    for mode in modes {
        fs::write(&workload, code).unwrap();
        let key = call(&config, "prepare", json!({}))["structuredContent"].clone();
        let retry = json!({"project":key["project"],"request_id":key["request_id"]});
        let mut args = retry.clone();
        args["input"] = json!("one");
        args["function"] = json!("fold");
        args["collector"] = json!(mode);
        let result = call(&config, "measure", args.clone());
        assert_eq!(result["isError"], false, "{runtime} {mode}: {result}");
        let body = &result["structuredContent"];
        assert_eq!(body["collector"], mode);
        assert_eq!(body["report"]["output"], 42);
        assert_eq!(body["events"][0]["measurement"]["value"], 1);
        let evidence = &body["evidence_quality"];
        assert_eq!(
            evidence["status"], "target_observed",
            "{runtime} {mode}: {body}"
        );
        assert!(evidence["matches"].as_u64().unwrap() > 0);
        // recovery must succeed even after the original workload disappears.
        fs::remove_file(&workload).unwrap();
        assert_eq!(call(&config, "request", retry), result);
        assert_eq!(call(&config, "measure", args.clone()), result);
        args["function"] = json!("changed");
        assert_eq!(call(&config, "measure", args)["isError"], true);
        let records = call(
            &config,
            "records",
            json!({"run":body["run"],"source":body["source"],"schema":evidence["schema"]}),
        );
        assert!(
            !records["structuredContent"]["records"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        call(&config, "runs", json!({}))["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
