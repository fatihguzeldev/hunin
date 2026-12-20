use hunin_core::execution::PreparedProcess;
use hunin_runtimes::{Limits, sdk::monitor};
use std::{env, fs, path::PathBuf, time::Duration};

#[test]
fn only_one_case_sensitive_monitor_target_is_allowed() {
    for name in ["step", "工", "App\\Worker::load", "Worker->step1"] {
        monitor::validate(name).unwrap();
    }
    for name in [
        "",
        "1go",
        "a\0",
        "a\nb",
        "a,b",
        "\\name",
        "Class::",
        "A->b::c",
        "xdebug_stop_function_monitor",
        "hunin_monitor_boundary",
        &"f".repeat(257),
    ] {
        assert!(monitor::validate(name).is_err(), "{name}");
    }
}

#[test]
#[ignore = "requires HUNIN_PHP and a matching HUNIN_XDEBUG"]
fn monitor_keeps_sdk_output_and_counts_only_calls_during_run() {
    let php = PathBuf::from(env::var_os("HUNIN_PHP").unwrap());
    let xdebug = PathBuf::from(env::var_os("HUNIN_XDEBUG").unwrap());
    for (target, expected) in [("Step", 3), ("step", 0), ("Task->work", 1), ("hrtime", 1)] {
        let area = tempfile::tempdir().unwrap();
        let source = area.path().join("probe.php");
        fs::write(
            &source,
            r#"<?php
function Step() { return 4; }
class Task { public function work() { return Step() + Step(); } }
Step();
function run(Hunin $h) {
    hrtime(true);
    $h->counter("rows", 17);
    return (new Task())->work() + Step();
}"#,
        )
        .unwrap();
        let directory = area.path().canonicalize().unwrap();
        let probe = monitor::prepare(
            &php,
            &directory.join("probe.php"),
            &directory,
            &xdebug,
            target,
        )
        .unwrap();
        let mut process = PreparedProcess::spawn(&probe.launch).unwrap();
        let wait = Duration::from_secs(10);
        process.await_ready(wait).unwrap();
        process.release().unwrap();
        assert!(process.wait_for_work(wait).unwrap());
        process.finish().unwrap();
        assert!(process.wait(wait).unwrap().success);
        let result = probe.extract("test", Limits::default()).unwrap();
        assert!(result.capture_complete);
        let find = |name| result.records.iter().find(|r| r.schema == name).unwrap();
        assert_eq!(find("prepared.report").payload["output"], 12);
        assert_eq!(find("sdk.event").payload["value"], 17);
        let row = find("php.monitor");
        assert_eq!(row.function.as_deref(), Some(target));
        assert_eq!(row.payload["calls"], expected);
        fs::write(
            area.path().join("monitor.json"),
            r#"{"function":"other","calls":0}"#,
        )
        .unwrap();
        assert!(probe.extract("test", Limits::default()).is_err());
    }
}

#[test]
#[ignore = "requires HUNIN_PHP and a matching HUNIN_XDEBUG"]
fn inactive_monitor_cannot_release_the_workload() {
    let php = PathBuf::from(env::var_os("HUNIN_PHP").unwrap());
    let xdebug = PathBuf::from(env::var_os("HUNIN_XDEBUG").unwrap());
    let area = tempfile::tempdir().unwrap();
    let source = area.path().join("probe.php");
    fs::write(&source, "<?php file_put_contents(__DIR__ . '/ran', '1');").unwrap();
    let mut probe = monitor::prepare(&php, &source, area.path(), &xdebug, "target").unwrap();
    probe
        .launch
        .environment
        .insert("XDEBUG_MODE".into(), "off".into());
    let mut process = PreparedProcess::spawn(&probe.launch).unwrap();
    process.await_ready(Duration::from_secs(10)).unwrap_err();
    assert!(!area.path().join("ran").exists());
}
