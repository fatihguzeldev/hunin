use super::{invoke, python, stdio};

use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{fs, path::Path};

fn call(config: &Path, name: &str, args: &Value) -> Value {
    let mut cmd = stdio::cli();
    cmd.arg(config);
    invoke(cmd, name, args)
}

#[test]
fn guide_to_frozen_measurement_replay_and_reopened_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let checkout = tmp.path().join("checkout");
    fs::create_dir(&checkout).unwrap();
    let root = tmp.path().join(".hunin");
    let id = || Project::new_id().unwrap();
    let ask = |name, args: &Value| {
        let mut cmd = super::isolated(tmp.path());
        cmd.current_dir(&checkout);
        invoke(cmd, name, args)
    };
    let projects = ask("hunin_find", &json!({"catalog":"projects"}));
    assert_eq!(projects["data"]["projects"], json!([]));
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
    let reopened = ask("hunin_find", &json!({"catalog":"projects"}));
    assert_eq!(reopened["data"]["projects"], json!([project]));
    assert!(root.join("sidecar.sqlite").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&root).unwrap().permissions().mode() & 0o077, 0);
    }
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
    // check before unbinding so no subsequent write can trigger catch-up.
    let history = super::wait_for_index(|| {
        ask(
            "hunin_find",
            &json!({"project":project,"selector":{"kind":"metric","key":"attempts"},"mode":"browse"}),
        )
    });
    let items = history["data"]["items"].as_array().unwrap();
    assert!(
        items.iter().any(|item| {
            let reference = &item["ref"];
            reference["kind"] == "record"
                && &reference["run"] == run
                && &reference["source"] == source
        }),
        "{history}"
    );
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
    assert!(fs::read_dir(checkout).unwrap().next().is_none());
    assert!(!tmp.path().join(".config/hunin/config.json").exists());
    assert_eq!(
        again["data"]["custom"]["status"]["cache_release"]["retained"],
        2
    );
}

fn one_off(config: &Path, project: &Value, intent: &Value) -> Value {
    let args = json!({"project":project,"request_id":Project::new_id().unwrap(),"intent":intent,"wait_ms":2000});
    let mut reply = call(config, "hunin_measure", &args);
    for _ in 0..5 {
        if reply["status"] == "terminal" {
            break;
        }
        reply = call(config, "hunin_measure", &args);
    }
    assert_eq!(reply["data"]["application_success"], true, "{reply}");
    reply
}

#[test]
fn one_off_checks_output_without_requiring_a_metric() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("host.json");
    let fixture = tmp.path().join("remainder.py");
    fs::write(&fixture, "def run(h):\n    return sum([3,5,7,9][:3])\n").unwrap();
    let loader = python::executable();
    fs::write(&config,json!({"data_root":tmp.path(),"project":"batch","producers":{"sum":{"runtime":"python","executable":loader,"workload":fixture}}}).to_string()).unwrap();
    let project = Project::create(tmp.path(), "batch").unwrap().binding();
    let preview = call(
        &config,
        "hunin_plan",
        &json!({"project":project,"boundary":"last batch","runtime":"python","details":{"input":"remainder","producer":"sum","checks":[{"scope":"total","mode":"output_equals","expected":24}]}}),
    );
    let binding = call(&config, "hunin_configure", &preview["next"]["arguments"]);
    let reply = one_off(&config, &json!(project), &binding["data"]["intent"]);
    assert_eq!(
        reply["checks"]["outputs"]["checks"][0]["outcome"], "failed",
        "{reply}"
    );
    assert_eq!(reply["checks"]["outputs"]["quantities"], json!({}));
}

#[test]
fn one_off_gate_checks_the_oracle_and_driver_content_across_bindings() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("host.json");
    let fixture = tmp.path().join("count.py");
    let p = Project::create(tmp.path(), "batch").unwrap();
    let project = json!(p.binding());
    let producer = json!({"runtime":"python","executable":python::executable(),"workload":fixture});
    fs::write(
        &config,
        json!({"data_root":tmp.path(),"project":"batch","producers":{"batch":producer}})
            .to_string(),
    )
    .unwrap();
    let quantity = json!({"source":"probe","schema":"sdk.event","version":1,"field":"value","derive":"value",
        "unit":"count","where":{"kind":"counter","name":"calls","unit":"count"},"population":"all calls","boundary":"batch"});
    let mut runs = Vec::new();
    for (expected, calls) in [(42, 7), (43, 7), (42, 3), (42, 7)] {
        fs::write(
            &fixture,
            format!("def run(h):\n    h.counter('calls', {calls})\n    return {expected}\n"),
        )
        .unwrap();
        let preview = call(
            &config,
            "hunin_plan",
            &json!({"project":project,"boundary":"batch","runtime":"python",
            "details":{"input":"fixed","producer":"batch","quantities":{"calls":quantity},
            "checks":[{"scope":"total","mode":"output_equals","expected":expected}]}}),
        );
        let binding = call(&config, "hunin_configure", &preview["next"]["arguments"]);
        for _ in 0..2 {
            let reply = one_off(&config, &project, &binding["data"]["intent"]);
            assert_eq!(
                reply["checks"]["outputs"]["checks"][0]["outcome"], "passed",
                "{reply}"
            );
            runs.push(reply["receipt"]["run"].as_str().unwrap().to_owned());
        }
    }
    let view = p.revision().unwrap().to_string();
    let arm = |i: usize| json!({"kind":"run","id":runs[i],"view":view});
    let driver = |i: usize| {
        let selected = call(
            &config,
            "hunin_open",
            &json!({"project":project,"lookup":{"run":runs[i]},"action":"select","details":{"quantity":"calls"}}),
        );
        let conditions = &selected["data"]["conditions"];
        assert!(conditions["observed"].get("driver").is_none());
        conditions["expected"]["driver"]["sha256"].clone()
    };
    let baseline = driver(0);
    assert_eq!(baseline.as_str().unwrap().len(), 64);
    assert_ne!(baseline, driver(4));
    assert_eq!(baseline, driver(6));
    for quantity in ["calls", "capture_elapsed"] {
        for (i, preserved) in [(1, true), (2, false)] {
            let comparison = call(
                &config,
                "hunin_compare",
                &json!({"project":project,"quantity":quantity,"baseline":[arm(0)],"changed":[arm(i)]}),
            );
            assert_eq!(
                comparison["data"]["result"]["checks_preserved"], preserved,
                "{comparison}"
            );
        }
    }
    // changed oracle, changed driver with the same oracle, then identical
    // contents approved under a different binding.
    for (start, preserved, status, exit) in [
        (2, false, "conditional", 4),
        (4, true, "conditional", 4),
        (6, true, "compatible", 0),
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_hunin"))
            .arg("--config")
            .arg(&config)
            .args([
                "--json",
                "compare",
                &runs[..2].join(","),
                &runs[start..start + 2].join(","),
                "--quantity",
                "calls",
                "--max-increase",
                "0",
            ])
            .output()
            .unwrap();
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        let result = &reply["data"]["result"];
        if start == 4 {
            assert_eq!(result["difference"], -4.0, "{result}");
        }
        assert_eq!(result["checks_preserved"], preserved, "{result}");
        assert_eq!(result["status"], status, "{result}");
        assert_eq!(output.status.code(), Some(exit), "{reply}");
    }
}
