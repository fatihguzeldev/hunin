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

fn python() -> std::path::PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .flat_map(|dir| {
            if cfg!(windows) {
                [dir.join("python.exe"), dir.join("python3.exe")]
            } else {
                [dir.join("python3"), dir.join("python")]
            }
        })
        .find(|path| path.is_file())
        .unwrap()
}

#[test]
fn guide_to_frozen_measurement_replay_and_reopened_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.json");
    let loader = python();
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
    let script=guide["data"]["example"].as_str().unwrap()
        .replace("def run(h):","def run(h):\n    h.counter('attempts',4)")
        .replace(r#""trials": ["#,r#""trials": [{"cleared": ["fonts"], "released": False}, {"cleared": ["images", "fonts"], "released": True}, "#);
    fs::write(&entry, &script).unwrap();
    assert_eq!(ask("hunin_configure", &stage)["data"], staged["data"]);
    let mut request = json!({"project":project,"verify_inputs":true,"runtime":"python",
             "boundary":"one fixture invocation","population":"all fixture caches",
             "details":{"input":"fixture","producer":w["producer"],"schemas":guide["data"]["records"]["schemas"]}});
    request["details"]["quantities"] = json!({
        "released":{"source":"probe","schema":"cache_release","where":{},"field":"bytes","unit":"bytes","derive":"sum","population":"all fixture caches","boundary":"one fixture invocation"},
        "attempts":{"source":"probe","schema":"sdk.event","version":1,"field":"value","derive":"value","unit":"count","where":{"kind":"counter","name":"attempts","unit":"count"},"population":"all fixture caches","boundary":"one fixture invocation","evidence":{"kind":"occurrence_total","scope":"enumerated trials","coverage":"exhaustive","zero":"explicit"}}
    });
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
    let measure = |ready: &Value| {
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
        measured
    };
    let args = &ready["next"]["arguments"];
    let measured = measure(&ready);
    let run = &measured["receipt"]["run"];
    let source = &measured["data"]["collection_source"];
    ask(
        "hunin_configure",
        &json!({"project":project,"action":"unbind","request_id":id(),"details":{"binding_revision":binding["receipt"]["binding_revision"]}}),
    );
    assert_eq!(ask("hunin_measure", args)["receipt"]["run"], *run);
    let rows = |schema| {
        ask("hunin_open",&json!({"project":project,"action":"records","lookup":{"run":run},"details":{"source":source,"schema":schema}}))["data"].clone()
    };
    let summary = rows("cache_retention");
    assert_eq!(
        summary["records"][0]["payload"]["minimal_clear_sets"],
        json!([["images"]])
    );
    assert_eq!(summary["records"].as_array().unwrap().len(), 1);
    assert_eq!(
        summary["records"][0]["payload"]["trials"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    for (name, total, count) in [("attempts", 4., 1), ("released", 6144., 2)] {
        let selection = ask(
            "hunin_open",
            &json!({"project":project,"lookup":{"run":run},"action":"select","details":{"quantity":name}}),
        );
        let result = &selection["data"]["result"];
        assert_eq!(result["value"].as_f64(), Some(total), "{selection}");
        assert_eq!(result["included"], count);
        assert_eq!(result["coverage"], "complete");
    }
    let releases = rows("cache_release");
    assert_eq!(releases["coverage"]["complete"], true);
    assert_eq!(releases["records"][0]["payload"]["bytes"], 4096);
    assert_eq!(releases["records"][1]["payload"]["bytes"], 2048);

    let recipe = json!({"run":{"kind":"run","id":run,"view":measured["view"]},"additions":{
        "driver":{"name":"fixture","version":"1"},"operation":"clear",
        "controls":[],"variables":[],"cases":{"fixed":{"expected":{}}},
        "checks":[{"scope":"output","mode":"output_equals","expected":{"ok":true}}]
    }});
    let derived = ask(
        "hunin_plan",
        &json!({"project":project,"key":"cache.clear","from_run":recipe}),
    );
    assert_eq!(
        derived["data"]["portable"]["schemas"], guide["data"]["records"]["schemas"],
        "{derived}"
    );
    let mut body = recipe;
    body["origin"] = json!("from_run");
    body["key"] = json!("cache.clear");
    body["previous"] = Value::Null;
    let saved = ask(
        "hunin_save",
        &json!({"project":project,"kind":"method","request_id":id(),"body":body}),
    );
    let method = json!({"kind":"entry","id":saved["receipt"]["entries"][0]["id"],"view":saved["receipt"]["revision"]});
    let method_request =
        json!({"project":project,"verify_inputs":true,"method":method,"case":"fixed"});
    let unbound = ask("hunin_plan", &method_request);
    assert_eq!(unbound["missing"], json!(["binding"]), "{unbound}");
    stage["request_id"] = json!(id());
    let restaged = ask("hunin_configure", &stage);
    let fresh = &restaged["data"];
    fs::write(
        Path::new(fresh["path"].as_str().unwrap()).join("probe.py"),
        &script,
    )
    .unwrap();
    let mut bind_request = method_request.clone();
    bind_request["details"] = json!({"producer":fresh["producer"]});
    let reviewed = ask("hunin_plan", &bind_request);
    assert_eq!(reviewed["next"]["name"], "hunin_configure", "{reviewed}");
    let approved = ask("hunin_configure", &reviewed["next"]["arguments"]);
    let ready = ask("hunin_plan", &method_request);
    assert_eq!(ready["next"]["name"], "hunin_measure", "{ready} {approved}");
    let again = measure(&ready);
    assert_ne!(again["receipt"]["run"], *run);
    assert_eq!(
        again["data"]["custom"]["status"]["cache_release"]["retained"],
        2
    );
}

#[test]
fn one_off_checks_output_without_requiring_a_metric() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("host.json");
    let fixture = tmp.path().join("remainder.py");
    fs::write(&fixture, "def run(h):\n    return sum([3,5,7,9][:3])\n").unwrap();
    let loader = python();
    fs::write(&config,json!({"data_root":tmp.path(),"project":"batch","grants":["*"],"producers":{"sum":{"runtime":"python","executable":loader,"workload":fixture}}}).to_string()).unwrap();
    let project = Project::create(tmp.path(), "batch").unwrap().binding();
    let preview = call(
        &config,
        "hunin_plan",
        &json!({"project":project,"boundary":"last batch","runtime":"python","details":{"input":"remainder","producer":"sum","checks":[{"scope":"total","mode":"output_equals","expected":24}]}}),
    );
    let binding = call(&config, "hunin_configure", &preview["next"]["arguments"]);
    let args = json!({"project":project,"request_id":Project::new_id().unwrap(),"intent":binding["data"]["intent"],"wait_ms":2000});
    let mut reply = call(&config, "hunin_measure", &args);
    for _ in 0..5 {
        if reply["status"] == "terminal" {
            break;
        }
        reply = call(&config, "hunin_measure", &args);
    }
    assert_eq!(reply["data"]["application_success"], true, "{reply}");
    assert_eq!(
        reply["checks"]["outputs"]["checks"][0]["outcome"], "failed",
        "{reply}"
    );
    assert_eq!(reply["checks"]["outputs"]["quantities"], json!({}));
}
