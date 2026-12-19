use hunin_core::execution::PreparedProcess;
use hunin_runtimes::{RuntimeKind, prepare};
use std::{fs, path::PathBuf, time::Duration};

#[test]
#[ignore = "requires HUNIN_NODE"]
fn node_keeps_workload_stdout_separate_from_control() {
    check_control(
        RuntimeKind::Node,
        "HUNIN_NODE",
        "control.cjs",
        include_str!("fixtures/control/control.cjs"),
    );
}

#[test]
#[ignore = "requires HUNIN_DENO"]
fn deno_keeps_workload_stdout_separate_from_control() {
    check_control(
        RuntimeKind::Deno,
        "HUNIN_DENO",
        "control.cjs",
        include_str!("fixtures/control/control.cjs"),
    );
}

#[test]
#[ignore = "requires HUNIN_BUN"]
fn bun_keeps_workload_stdout_separate_from_control() {
    check_control(
        RuntimeKind::Bun,
        "HUNIN_BUN",
        "control.cjs",
        include_str!("fixtures/control/control.cjs"),
    );
}

#[test]
#[ignore = "requires HUNIN_PYTHON"]
fn cpython_keeps_workload_stdout_separate_from_control() {
    check_control(
        RuntimeKind::CPython,
        "HUNIN_PYTHON",
        "control.py",
        include_str!("fixtures/control/control.py"),
    );
}

#[test]
#[ignore = "requires HUNIN_PYPY"]
fn pypy_keeps_workload_stdout_separate_from_control() {
    check_control(
        RuntimeKind::PyPy,
        "HUNIN_PYPY",
        "control.py",
        include_str!("fixtures/control/control.py"),
    );
}

#[test]
#[ignore = "requires HUNIN_RUBY"]
fn ruby_keeps_workload_stdout_separate_from_control() {
    check_control(
        RuntimeKind::CRuby,
        "HUNIN_RUBY",
        "control.rb",
        include_str!("fixtures/control/control.rb"),
    );
}

#[test]
#[ignore = "requires HUNIN_JAVA"]
fn java_keeps_workload_stdout_separate_from_control() {
    check_control(
        RuntimeKind::HotSpot,
        "HUNIN_JAVA",
        "ControlWorkload.java",
        include_str!("fixtures/control/ControlWorkload.java"),
    );
}

#[test]
#[ignore = "requires HUNIN_GO"]
fn go_keeps_workload_stdout_separate_from_control() {
    check_control(
        RuntimeKind::Go,
        "HUNIN_GO",
        "control.go",
        include_str!("fixtures/control/control.go"),
    );
}

#[test]
#[ignore = "requires HUNIN_PHP and HUNIN_XDEBUG"]
fn php_keeps_workload_stdout_separate_from_control() {
    check_control(
        RuntimeKind::PHP,
        "HUNIN_PHP",
        "control.php",
        include_str!("fixtures/control/control.php"),
    );
}

#[test]
#[ignore = "requires HUNIN_DOTNET"]
fn clr_keeps_workload_stdout_separate_from_control() {
    check_control(
        RuntimeKind::CoreCLR,
        "HUNIN_DOTNET",
        "control.cs",
        include_str!("fixtures/control/control.cs"),
    );
}

fn check_control(kind: RuntimeKind, variable: &str, filename: &str, source: &str) {
    let name = format!("{kind:?}");
    #[cfg(unix)]
    let root = tempfile::Builder::new()
        .prefix("hnc-")
        .tempdir_in("/tmp")
        .unwrap();
    #[cfg(not(unix))]
    let root = tempfile::Builder::new().prefix("hnc-").tempdir().unwrap();
    let expected: &[u8] = if cfg!(windows)
        && matches!(
            kind,
            RuntimeKind::CPython | RuntimeKind::PyPy | RuntimeKind::CRuby
        ) {
        b"HUNIN_READY\r\nHUNIN_WORK_COMPLETE\r\npartial"
    } else {
        b"HUNIN_READY\nHUNIN_WORK_COMPLETE\npartial"
    };
    let executable = PathBuf::from(std::env::var_os(variable).expect(variable));
    let directory = root.path().join(&name);
    let area = directory.join("capture");
    fs::create_dir(&directory).unwrap();
    fs::create_dir(&area).unwrap();
    let workload = directory.join(filename);
    fs::write(&workload, source).unwrap();
    let prepare_in = |area: &std::path::Path| {
        let mut runtime = if kind == RuntimeKind::PHP {
            hunin_runtimes::php::prepare(
                &executable,
                &PathBuf::from(std::env::var_os("HUNIN_XDEBUG").unwrap()),
                &workload,
                area,
            )
        } else {
            prepare(kind, &executable, &workload, area)
        }
        .unwrap_or_else(|error| panic!("{name}: {error}"));
        runtime
            .launch
            .environment
            .insert("HUNIN_FINALIZE_GATE".into(), "1".into());
        runtime
    };
    let prepared = prepare_in(&area);
    assert_eq!(
        prepared.launch.environment["HUNIN_CONTROL_PROTOCOL"],
        if kind == RuntimeKind::Go {
            "nonce-start-lines"
        } else {
            "nonce-lines-v1"
        }
    );
    assert!(
        !prepared
            .launch
            .environment
            .contains_key("HUNIN_CONTROL_TOKEN")
    );
    let mut process = PreparedProcess::spawn(&prepared.launch).unwrap();
    process.await_start(Duration::from_secs(60)).unwrap();
    assert!(process.release().is_err());
    process.await_ready(Duration::from_secs(15)).unwrap();
    assert!(!prepared.report_path.exists());
    process.release().unwrap();
    assert!(
        process.wait_for_work(Duration::from_secs(30)).unwrap(),
        "{name}: completion deadline"
    );
    assert!(
        prepared.report_path.exists(),
        "{name}: accepted application text before the helper exported its outcome"
    );
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&prepared.report_path).unwrap()).unwrap();
    assert_eq!(report["outcome"], "completed", "{name}: {report}");
    assert_eq!(report["output"], "done", "{name}: {report}");
    process.finish().unwrap();
    let outcome = process.wait(Duration::from_secs(10)).unwrap();
    assert!(outcome.success, "{name}: {outcome:?}");
    assert!(
        outcome.measured_elapsed.unwrap() >= Duration::from_millis(120),
        "{name}: premature completion {outcome:?}"
    );
    assert_eq!(
        outcome.stdout, expected,
        "{name}: application bytes changed"
    );

    let legacy_area = directory.join("legacy");
    fs::create_dir(&legacy_area).unwrap();
    fs::write(&workload, legacy_workload(kind)).unwrap();
    let mut legacy = prepare_in(&legacy_area);
    legacy.launch.environment.remove("HUNIN_CONTROL_PROTOCOL");
    let mut process = PreparedProcess::spawn(&legacy.launch).unwrap();
    process.await_ready(Duration::from_secs(15)).unwrap();
    process.release().unwrap();
    assert!(
        process.wait_for_work(Duration::from_secs(30)).unwrap(),
        "{name}: completion deadline"
    );
    assert!(legacy.report_path.exists());
    process.finish().unwrap();
    let outcome = process.wait(Duration::from_secs(10)).unwrap();
    assert!(outcome.success, "{name}: legacy {outcome:?}");
    assert!(
        outcome.stdout == b"HUNIN_WORK_COMPLETE\n" || outcome.stdout == b"HUNIN_WORK_COMPLETE\r\n",
        "{name}: legacy stdout convention changed: {outcome:?}"
    );
}

fn legacy_workload(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Node | RuntimeKind::Deno | RuntimeKind::Bun => "exports.run=()=> 'done';",
        RuntimeKind::CPython | RuntimeKind::PyPy => "def run(): return 'done'\n",
        RuntimeKind::CRuby => "module HuninWorkload;def self.run;'done';end;end\n",
        RuntimeKind::HotSpot => {
            "public class ControlWorkload {public static Object run(){return \"done\";}}\n"
        }
        RuntimeKind::Go => "package main\nfunc run()any{return \"done\"}\n",
        RuntimeKind::PHP => "<?php function run(){return 'done';}\n",
        RuntimeKind::CoreCLR => {
            "public static class ControlWorkload{public static object Run(){return \"done\";}}\n"
        }
    }
}

#[test]
#[ignore = "requires HUNIN_GO"]
fn go_only_releases_work_for_an_exact_gate_command() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let root = tempfile::tempdir().unwrap();
    let workload = root.path().join("work.go");
    fs::write(&workload, "package main\nfunc run() any { return 42 }\n").unwrap();
    let executable = PathBuf::from(std::env::var_os("HUNIN_GO").unwrap());
    let area = root.path().join("capture");
    fs::create_dir(&area).unwrap();
    let runtime = prepare(RuntimeKind::Go, &executable, &workload, &area).unwrap();
    for (i, (command, expected)) in [
        (" HUNIN_GO\n", "failed"),
        ("HUNIN_GO \n", "failed"),
        ("HUNIN_GO", "failed"),
        ("HUNIN_STOP\n", "cancelled"),
        ("", "cancelled"),
        ("HUNIN_GO\r\n", "completed"),
    ]
    .into_iter()
    .enumerate()
    {
        let report = area.join(format!("report-{i}"));
        let mut child = Command::new(&runtime.launch.program)
            .current_dir(&area)
            .arg(area.join(format!("profile-{i}")))
            .arg(&report)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(command.as_bytes())
            .unwrap();
        let status = child.wait().unwrap();
        let result: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_eq!(result["outcome"], expected, "{command:?}");
        assert_eq!(status.success(), expected != "failed");
        assert_eq!(result["output"] == 42, expected == "completed");
    }
}
