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
    wire::decode(&reply)
}

#[path = "wire.rs"]
mod wire;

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
    // retries must use their original arguments, even after input removal.
    if options.get("digest").is_none() {
        let prepared = discover(config);
        for key in ["project", "request_id", "digest"] {
            if options.get(key).is_none() {
                options[key] = prepared[key].clone();
            }
        }
    }
    let fields = options.as_object_mut().unwrap();
    let key = fields.remove("request_id").unwrap();
    let project = fields.remove("project").unwrap();
    options["kind"] = json!("producer");
    options["producer"] = json!("fixture");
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
