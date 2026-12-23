#![cfg(target_os = "macos")]

use hunin_capture::{candidates, preview, record};
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[test]
fn counters_match_independent_sdk_reads_on_a_blocked_process() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("counter");
    assert!(
        Command::new("cc")
            .args(["-Wall", "-Werror", "tests/fixtures/macos_counters.c", "-o"])
            .arg(&exe)
            .status()
            .unwrap()
            .success()
    );
    let mut child = Command::new(&exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    assert_eq!(
        BufReader::new(child.stdout.take().unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap(),
        "ready"
    );
    let check = || {
        let raw = Command::new(&exe).arg(pid.to_string()).output().unwrap();
        assert!(raw.status.success());
        String::from_utf8(raw.stdout)
            .unwrap()
            .split_whitespace()
            .map(|s| s.parse::<u64>().unwrap())
            .collect::<Vec<_>>()
    };
    let before = check();
    let plan = json!({"pid":pid,"sources":[{"id":"hardware","optional":true}],"duration_ms":100,"interval_ms":20});
    let preview = preview(&plan).unwrap();
    let mut rows = Vec::new();
    record(
        &plan,
        &preview,
        &mut |_, r| {
            rows.push(r);
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    let after = check();
    child.stdin.take().unwrap().write_all(b"x").unwrap();
    assert!(child.wait().unwrap().success());
    assert!(rows.len() >= before.len());
    for (i, row) in rows.iter().enumerate() {
        let index = i % before.len();
        let field = &preview["sources"][0]["events"][index];
        assert_eq!(row["native_field"], field["native"]);
        assert_eq!(row["core_type"], field["core_type"]);
        let raw = row["raw_count"].as_u64().unwrap();
        assert!((before[index]..=after[index]).contains(&raw), "{row}");
        if raw == 0 {
            assert!(row.get("value").is_none());
        } else {
            assert_eq!(row["value"], raw);
            if index % 2 == 0 && rows[i + 1]["value"].is_u64() {
                assert_eq!(row["paired_instructions"], rows[i + 1]["value"]);
            }
        }
    }
}

#[test]
fn native_dictionary_belongs_to_the_running_cpu() {
    let discovery = candidates(&json!({"source":"hardware"})).unwrap();
    let profile = &discovery["host"]["profile_sources"];
    assert_eq!(profile["scope"], "process");
    let db = &profile["processor_definitions"];
    let output = Command::new("/usr/sbin/sysctl")
        .args(["-n", "hw.cputype", "hw.cpusubtype", "hw.cpufamily"])
        .output()
        .unwrap();
    let ids = String::from_utf8(output.stdout)
        .unwrap()
        .split_whitespace()
        .map(|n| format!("{:x}", n.parse::<i64>().unwrap() as u32))
        .collect::<Vec<_>>();
    let path = std::path::PathBuf::from(format!("/usr/share/kpep/cpu_{}.plist", ids.join("_")));
    if !path.exists() {
        assert!(db["error"].is_string());
        return;
    }
    assert_eq!(db["file"], path.canonicalize().unwrap().to_str().unwrap());
    let native = Command::new("/usr/bin/plutil")
        .args(["-extract", "system.cpu.events", "json", "-o", "-"])
        .arg(path)
        .output()
        .unwrap();
    if native.status.success() {
        let events: serde_json::Value = serde_json::from_slice(&native.stdout).unwrap();
        assert_eq!(events, db["native"]["system"]["cpu"]["events"]);
        assert_eq!(events.as_object().unwrap().len(), db["cpu_event_count"]);
    }
}

#[test]
fn late_hardware_reviews_the_same_native_definitions() {
    let plan =
        json!({"pid":std::process::id(),"duration_ms":300,"interval_ms":35,"sources":["process"]});
    let mut with_hardware = plan.clone();
    with_hardware["sources"] = json!(["hardware"]);
    let definitions = preview(&with_hardware).unwrap()["sources"][0]["events"].clone();
    let first = std::cell::Cell::new(false);
    let mut outcome = json!(null);
    let mut request =
        Some(json!({"action":"add_source","id":"late-counters","source":"hardware"}).to_string());
    let summary = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |source, row| {
            if source == "process" {
                first.set(true);
            }
            if source == "@control" {
                outcome = row;
            }
            Ok(())
        },
        &mut || Ok(if first.get() { request.take() } else { None }),
    )
    .unwrap();
    if summary["sources"][1]["id"] == "hardware" {
        assert_eq!(outcome["status"], "applied");
        assert_eq!(summary["sources"][1]["generation"], "late-counters");
        assert_eq!(summary["sources"][1]["events"], definitions);
    } else {
        // Some hosts expose the API but withhold both accounting fields.
        assert_eq!(outcome["status"], "refused");
        assert!(outcome["reason"].as_str().unwrap().contains("zero cannot"));
    }
}
