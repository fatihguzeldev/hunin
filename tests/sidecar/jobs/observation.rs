use super::{Fixture, key, python};
use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
};

#[test]
fn early_exit_keeps_the_run_and_the_partial_series_across_clients() {
    let f = Fixture::new(0);
    let config = f.root.path().join("host.json");
    // the target remains alive until the first durable sample has been published.
    let mut target = Command::new(python::executable())
        .args([
            "-c",
            "import sys; print('ready', flush=True); sys.stdin.readline()",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = BufReader::new(target.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(ready, "ready");
    let instance = hunin_app::borrowed::inspect_process(target.id()).unwrap();
    let id = key();
    let request = json!({"request_id":id, "intent":{
        "kind":"observe", "target":instance,
        "observations":[
            {"key":"resident","need":"snapshot","requirements":{"unit":"bytes"}},
            {"key":"cpu","need":"delta","requirements":{"unit":"ns","kind":"counter"}}
        ],
        "schedule":{"count":2,"interval_ms":2000}
    }});
    let queued = f.call("hunin_measure", request.clone());
    assert!(
        matches!(queued["status"].as_str(), Some("pending" | "accepted")),
        "{queued}"
    );
    let live = f.until(&json!(id), "observing");
    let run = live["receipt"]["run"].as_str().unwrap();
    drop(target.stdin.take());
    assert!(target.wait().unwrap().success());

    let failed = f.until(&json!(id), "failed");
    assert_eq!(failed["status"], "terminal", "{failed}");
    assert_eq!(failed["receipt"]["run"], run);
    assert_eq!(failed["receipt"]["request_id"], id);
    assert_eq!(failed["data"]["error"]["kind"], "process_gone", "{failed}");
    assert_eq!(failed["data"]["collection_complete"], false);
    assert_eq!(failed["data"]["cleanup_pending"], false);
    assert_eq!(failed["data"]["series_count"], 1);
    assert_eq!(failed["observations"]["resident"]["coverage"], "observed");
    assert_eq!(failed["observations"]["cpu"]["coverage"], "unknown");

    let project = Project::open(f.root.path(), "jobs").unwrap();
    let revision = project.revision().unwrap();
    assert_eq!(
        hunin_app::borrowed::summary(&project, run).unwrap().samples,
        1
    );
    let source = project
        .source(&project.reference(run), "resources")
        .unwrap()
        .status()
        .unwrap();
    assert!(source.closed);
    assert_eq!(source.gap_count, 1);
    assert_eq!(f.call("hunin_measure", request), failed);
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_hunin"))
            .arg("--config")
            .arg(&config)
            .args(args)
            .output()
            .unwrap()
    };
    let read = |action: &str| -> Value {
        let output = cli(&["--json", action, &id]);
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    };
    assert_eq!(read("status"), failed);
    let human = cli(&["status", &id]);
    assert!(human.status.success());
    let text = String::from_utf8(human.stdout).unwrap();
    for item in [run, "process_gone", "incomplete", "samples"] {
        assert!(text.contains(item), "{text}");
    }
    let recovery = read("recover");
    let original = &recovery["data"]["request"];
    assert_eq!(original["receipt"], failed["receipt"]);
    assert_eq!(original["phase"], "failed");
    assert_eq!(original["data"], failed["data"]);
    assert_eq!(read("status"), failed);
    assert_eq!(cli(&["wait", &id]).status.code(), Some(1));
    assert_eq!(project.revision().unwrap(), revision);
}
