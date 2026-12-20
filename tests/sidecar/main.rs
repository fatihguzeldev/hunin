use serde_json::Value;
use std::{
    process::Command,
    time::{Duration, Instant},
};

mod context;
mod jobs;
#[path = "../support/python.rs"]
mod python;
mod read;
mod sdk;
mod settings;
#[path = "../support/stdio.rs"]
mod stdio;

fn isolated(home: &std::path::Path) -> Command {
    let mut cmd = stdio::cli();
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("HUNIN_CONFIG");
    cmd
}

fn invoke(cmd: Command, name: &str, args: &Value) -> Value {
    let result = stdio::call(cmd, name, args);
    let reply: Value = serde_json::from_str(
        result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}: {result}")),
    )
    .unwrap();
    assert_ne!(reply["status"], "error", "{name}: {reply}");
    reply
}

fn wait_for_index(mut find: impl FnMut() -> Value) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let reply = find();
        if reply["status"] == "complete" {
            assert_eq!(reply["search"], "complete", "{reply}");
            assert_eq!(reply["cutoff"], reply["view"], "{reply}");
            return reply;
        }
        assert_eq!(reply["status"], "incomplete", "{reply}");
        assert_eq!(reply["search"], "partial", "{reply}");
        let reasons = reply["reasons"].as_array().unwrap();
        assert!(
            !reasons.is_empty()
                && reasons.iter().all(|r| matches!(
                    r.as_str(),
                    Some("index lag" | "index unavailable" | "deadline")
                )),
            "{reply}"
        );
        assert!(Instant::now() < deadline, "index did not catch up: {reply}");
        std::thread::sleep(Duration::from_millis(20));
    }
}
