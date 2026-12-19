//! each request uses a fresh stdio connection to the same project.
use super::stdio;
use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

pub fn invoke(path: &Path, name: &str, args: Value) -> Value {
    let mut cmd = stdio::cli();
    cmd.arg(path);
    let reply = stdio::call(cmd, name, &args);
    let mut v: Value = serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(reply["isError"], v["status"] == "error", "{v}");
    for tag in v
        .as_object_mut()
        .unwrap()
        .remove("numbers")
        .unwrap_or(json!([]))
        .as_array()
        .unwrap()
    {
        let mut slot = &mut v;
        for key in tag["path"].as_array().unwrap() {
            slot = if let Some(k) = key.as_str() {
                &mut slot[k]
            } else {
                &mut slot[key.as_u64().unwrap() as usize]
            };
        }
        assert_eq!(slot, &tag["value"]);
        *slot = serde_json::from_str(tag["value"].as_str().unwrap()).unwrap();
    }
    v
}

pub fn fixture(config: &Path, root: &Path, project: &str, producer: Value) {
    Project::create(root, project).unwrap();
    fs::write(
        config,
        json!({"data_root":root,"project":project,"producers":{"fixture":producer}}).to_string(),
    )
    .unwrap();
}

pub fn discover(config: &Path) -> Value {
    let mut reply = invoke(
        config,
        "hunin_find",
        json!({"catalog":"producers","filters":{"producer":"fixture"}}),
    );
    assert_eq!(reply["status"], "complete", "{reply}");
    let mut data = reply["data"].take();
    data["project"] = reply["project"].take();
    data
}

pub fn open(config: &Path, action: &str, mut details: Value) -> Value {
    let run = details.as_object_mut().unwrap().remove("run").unwrap();
    invoke(
        config,
        "hunin_open",
        json!({"action":action,"lookup":{"run":run},"details":details}),
    )
}

pub fn finish(config: &Path, mut receipt: Value) -> Value {
    let start = Instant::now();
    while matches!(receipt["status"].as_str(), Some("pending" | "accepted")) {
        assert!(start.elapsed() < Duration::from_secs(120), "{receipt}");
        receipt = invoke(
            config,
            "hunin_open",
            json!({"lookup":{"request_id":receipt["receipt"]["request_id"]},"wait_ms":2000}),
        );
    }
    if receipt["status"] == "error" {
        return receipt;
    }
    assert_eq!(receipt["status"], "terminal", "{receipt}");
    assert!(receipt["receipt"]["run"].is_string(), "{receipt}");
    open(
        config,
        "measurements",
        json!({"run":receipt["receipt"]["run"]}),
    )
}

pub fn start(config: &Path, mut options: Value) -> Value {
    let prepared = discover(config);
    let key = options
        .as_object_mut()
        .unwrap()
        .remove("request_id")
        .unwrap_or(prepared["request_id"].clone());
    let project = options
        .as_object_mut()
        .unwrap()
        .remove("project")
        .unwrap_or(prepared["project"].clone());
    options["kind"] = json!("producer");
    options["producer"] = prepared["producer"].clone();
    options["digest"] = prepared["digest"].clone();
    invoke(
        config,
        "hunin_measure",
        json!({"project":project,"request_id":key,"intent":options,"wait_ms":2000}),
    )
}

pub fn measure(config: &Path, options: Value) -> Value {
    finish(config, start(config, options))
}

pub fn runs(config: &Path) -> Value {
    invoke(config, "hunin_find", json!({"catalog":"runs"}))
}
