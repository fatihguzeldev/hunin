use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{
    fs,
    process::Command,
    time::{Duration, Instant},
};
use tempfile::TempDir;

fn isolated() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("evidence");
    Project::create(&root, "demo").unwrap();
    fs::write(
        dir.path().join("config.json"),
        json!({"data_root":root}).to_string(),
    )
    .unwrap();
    dir
}

fn invoke(dir: &TempDir, args: &[&str], code: i32) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_hunin"))
        .current_dir(dir.path())
        .args(["--config", "config.json", "--json"])
        .args(args)
        .output()
        .unwrap();
    let value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"));
    assert_eq!(
        output.status.code(),
        Some(code),
        "{args:?} {value} {output:?}"
    );
    value
}

#[test]
fn detached_observation_can_be_sampled_and_closed_from_another_session() {
    let dir = isolated();
    let pid = std::process::id().to_string();
    let attached = invoke(
        &dir,
        &[
            "attach",
            &pid,
            "--duration",
            "30s",
            "--interval",
            "1s",
            "--detach",
        ],
        0,
    );
    let key = &attached["receipt"]["request_id"].as_str().unwrap()[..10];
    let started = Instant::now();
    let run = loop {
        let current = invoke(&dir, &["status", key], 0);
        if current["phase"] == "observing" {
            break current["receipt"]["run"].clone();
        }
        assert_ne!(
            current["status"], "terminal",
            "observation ended before control was possible: {current}"
        );
        assert!(started.elapsed() < Duration::from_secs(10), "{current}");
        std::thread::sleep(Duration::from_millis(50));
    };
    let timed = invoke(&dir, &["wait", key, "--timeout", "0"], 124);
    assert_eq!(timed["phase"], "observing");
    let snapshot = Project::new_id().unwrap();
    let recover = ["recover", key, "--request-id", &snapshot];
    let live = invoke(&dir, &recover, 0);
    invoke(&dir, &["request", "sample", key], 0);
    invoke(&dir, &["detach", key], 0);
    let end = invoke(&dir, &["wait", key, "--timeout", "10"], 0);
    assert_eq!(end["receipt"]["run"], run);
    assert_eq!(end["data"]["ownership"], "borrowed");
    assert!(end["data"]["series_count"].as_u64().unwrap() >= 2);
    assert_eq!(invoke(&dir, &["status", key], 0), end);

    // recovery completed while the observed request was still running.
    assert_eq!(live["status"], "committed", "{live}");
    assert_eq!(live["receipt"]["request_id"], snapshot);
    assert_eq!(live["data"]["request"]["status"], "pending");
    assert_eq!(invoke(&dir, &recover, 0), live);
    assert_eq!(
        invoke(&dir, &["wait", &snapshot, "--timeout", "0"], 0),
        live
    );
    assert_eq!(live["next"]["name"], "hunin_open");
    let next = live["next"]["arguments"]["lookup"]["request_id"]
        .as_str()
        .unwrap();
    assert_eq!(next, end["receipt"]["request_id"]);
    assert_eq!(invoke(&dir, &["status", next], 0), end);
}

#[test]
fn scope_is_explicit_and_replay_does_not_allocate_another_run() {
    let dir = isolated();
    invoke(&dir, &["project", "create", "other"], 0);
    let err = invoke(&dir, &["history"], 1);
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("choose a project")
    );
    let key = Project::new_id().unwrap();
    let mut args = [
        "-p",
        "demo",
        "request",
        "create-run",
        "--label",
        "output",
        "--request-id",
        &key,
    ];
    let created = invoke(&dir, &args, 0);
    assert!(created["receipt"]["run"].is_string(), "{created}");
    assert_eq!(invoke(&dir, &args, 0)["receipt"], created["receipt"]);
    args[5] = "changed";
    let conflict = invoke(&dir, &args, 1);
    assert_eq!(conflict["error"]["code"], "conflict");
    assert_eq!(conflict["error"]["commit"], "none");
    invoke(&dir, &["-p", "other", "status", &key], 1);
    let history = invoke(&dir, &["-p", "demo", "history"], 0);
    assert_eq!(history["data"]["items"].as_array().unwrap().len(), 1);
}

#[test]
fn discovery_is_offline_and_argument_errors_are_machine_readable() {
    let dir = isolated();
    for args in [&["mcp", "--help"][..], &["record", "--help"], &["-h"]] {
        let result = Command::new(env!("CARGO_BIN_EXE_hunin"))
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success() && !result.stdout.is_empty(),
            "{args:?}: {result:?}"
        );
    }
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let result = Command::new(env!("CARGO_BIN_EXE_hunin"))
            .args(["completions", shell])
            .output()
            .unwrap();
        assert!(result.status.success(), "{shell}: {result:?}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("record"));
    }
    assert_eq!(invoke(&dir, &["attach", "abc"], 2)["status"], "error");
}
