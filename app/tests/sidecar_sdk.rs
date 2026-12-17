//! Use a fresh stdio host for every call, including replay and reads.
use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn call(config: &Path, name: &str, args: &Value) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hunin"))
        .arg("mcp")
        .arg(config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for msg in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":args}}),
    ] {
        writeln!(stdin, "{msg}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{name}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let v: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(v["id"], 2, "{name}: {v}");
    let reply: Value = serde_json::from_str(
        v["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}: {v}")),
    )
    .unwrap();
    assert_ne!(reply["status"], "error", "{name}: {reply}");
    reply
}

#[test]
fn guide_to_frozen_measurement_replay_and_reopened_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.json");
    let loader = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .flat_map(|dir| {
            if cfg!(windows) {
                [dir.join("python.exe"), dir.join("python3.exe")]
            } else {
                [dir.join("python3"), dir.join("python")]
            }
        })
        .find(|path| path.is_file())
        .unwrap();
    let root = tmp.path().join("data");
    fs::write(
        &config,
        json!({"data_root":root,"project":"abc","grants":["*"],"runtimes":{"python":loader}})
            .to_string(),
    )
    .unwrap();
    let id = || Project::new_id().unwrap();
    let ask = |name, args: &Value| call(&config, name, args);
    let guide = ask(
        "hunin_guide",
        &json!({"language":"python","runtime":"python","topic":"records"}),
    );
    assert!(!root.exists());
    let created = ask(
        "hunin_configure",
        &json!({"action":"create_project","request_id":id(),"details":{"id":"abc"}}),
    );
    let project = &created["project"];
    let mut stage = guide["data"]["next"]["arguments"].clone();
    stage["project"] = project.clone();
    stage["request_id"] = json!(id());
    let staged = ask("hunin_configure", &stage);
    let w = &staged["data"];
    let dir = Path::new(w["path"].as_str().unwrap());
    let entry = dir.join("probe.py");
    fs::write(&entry, guide["data"]["example"].as_str().unwrap()).unwrap();
    assert_eq!(ask("hunin_configure", &stage)["data"], staged["data"]);
    let mut request = json!({"project":project,"verify_inputs":true,"runtime":"python",
             "boundary":"one fixture invocation","population":"all fixture caches",
             "details":{"input":"fixture","producer":w["producer"],"schemas":guide["data"]["records"]["schemas"]}});
    let preview = ask("hunin_plan", &request);
    assert_eq!(preview["next"]["name"], "hunin_configure", "{preview}");
    let binding = ask("hunin_configure", &preview["next"]["arguments"]);
    request["details"]["producer"] = binding["receipt"]["producer"].clone();
    fs::write(
        &entry,
        "raise AssertionError('mutable editor directory was executed')",
    )
    .unwrap();
    let release = ask(
        "hunin_configure",
        &json!({"project":project,"action":"release_sdk","request_id":id(),"details":{"workspace":w["workspace"]}}),
    );
    assert_eq!(release["status"], "incomplete");
    assert!(dir.exists());
    ask("hunin_configure", &release["next"]["arguments"]);
    assert!(!dir.exists());
    assert_eq!(ask("hunin_configure", &stage)["data"]["available"], false);
    let ready = ask("hunin_plan", &request);
    assert_eq!(ready["next"]["name"], "hunin_measure", "{ready}");
    let mut args = ready["next"]["arguments"].clone();
    args["wait_ms"] = json!(2000);
    let mut measured = ask("hunin_measure", &args);
    for _ in 0..5 {
        if measured["status"] == "terminal" {
            break;
        }
        measured = ask("hunin_measure", &args);
    }
    assert_eq!(measured["phase"], "succeeded", "{measured}");
    let run = &measured["receipt"]["run"];
    let source = &measured["data"]["collection_source"];
    ask(
        "hunin_configure",
        &json!({"project":project,"action":"unbind","request_id":id(),"details":{"binding_revision":binding["receipt"]["binding_revision"]}}),
    );
    assert_eq!(ask("hunin_measure", &args)["receipt"]["run"], *run);
    let rows = |schema| {
        ask("hunin_open",&json!({"project":project,"action":"records","lookup":{"run":run},"details":{"source":source,"schema":schema}}))["data"].clone()
    };
    let summary = rows("cache_retention");
    assert_eq!(
        summary["records"][0]["payload"]["minimal_clear_sets"],
        json!([["images"]])
    );
    let releases = rows("cache_release");
    assert_eq!(releases["coverage"]["complete"], true);
    assert_eq!(releases["records"][0]["payload"]["bytes"], 4096);
    assert_eq!(releases["records"][1]["payload"]["bytes"], 2048);
}
