mod node;
#[path = "../support/producer.rs"]
mod producer;
mod protocol;
mod python;
mod sampled;
#[path = "../support/stdio.rs"]
mod stdio;
use serde_json::{Value, json};
use std::{path::Path, process::Command};
use tempfile::TempDir;

fn settings(dir: &TempDir, runtime: &str, executable: &Path, workload: &str) -> std::path::PathBuf {
    let path = dir.path().join("settings.json");
    if !path.exists() {
        producer::fixture(
            &path,
            dir.path(),
            "example",
            json!({"capture":runtime,"executable":executable,"workload":dir.path().join(workload)}),
        );
    }
    path
}

fn node_settings(dir: &TempDir) -> std::path::PathBuf {
    let node =
        std::env::var_os("HUNIN_NODE").unwrap_or_else(|| std::env::current_exe().unwrap().into());
    settings(dir, "node", Path::new(&node), "workload.cjs")
}
fn server(dir: &TempDir) -> Command {
    let mut cmd = stdio::cli();
    cmd.arg(node_settings(dir));
    cmd
}

fn query(path: &Path, action: &str, options: Value) -> Value {
    match action {
        "capture" => producer::measure(path, options),
        "compare" => {
            let view = producer::runs(path)["view"].clone();
            let arm = |k: &str| {
                options[k]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|id| json!({"kind":"run","id":id,"view":view}))
                    .collect::<Vec<_>>()
            };
            let mut cmd = stdio::cli();
            cmd.arg(path);
            let r = stdio::call(
                cmd,
                "hunin_compare",
                &json!({"quantity":"process_cpu","baseline":arm("baseline"),"changed":arm("changed")}),
            );
            serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
        }
        _ => producer::open(path, action, options),
    }
}
fn call(dir: &TempDir, action: &str, options: Value) -> Value {
    query(&node_settings(dir), action, options)
}
