use hunin_core::execution::PreparedProcess;
use hunin_runtimes::{RuntimeKind, prepare, sdk};
use std::{fs, path::PathBuf, time::Duration};

fn selected(key: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(key).expect(key))
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON and HUNIN_PYPY"]
fn mismatched_python_rejects_readiness_before_work() {
    for (kind, key) in [
        (RuntimeKind::PyPy, "HUNIN_PYTHON"),
        (RuntimeKind::CPython, "HUNIN_PYPY"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let workload = dir.path().join("work.py");
        fs::write(&workload, "open('entered', 'x').close()").unwrap();
        let prepared = prepare(kind, &selected(key), &workload, dir.path()).unwrap();
        let mut process = PreparedProcess::spawn(&prepared.launch).unwrap();
        let error = process.await_ready(Duration::from_secs(10)).unwrap_err();
        assert!(error.to_string().contains("expected "), "{error}");
        assert!(!dir.path().join("entered").exists());
    }
}

fn sdk_capture(kind: RuntimeKind, runtime: &str, language: &str, schema: &str) {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    sdk::scaffold(language, &work).unwrap();
    let workload = work.join(sdk::example(language).unwrap().0);
    let xdebug = (kind == RuntimeKind::PHP).then(|| selected("HUNIN_XDEBUG"));
    let prepared = sdk::exact::prepare(
        kind,
        &selected(runtime),
        &workload,
        dir.path(),
        xdebug.as_deref(),
    )
    .unwrap();
    let mut process = PreparedProcess::spawn(&prepared.launch).unwrap();
    let timeout = Duration::from_secs(15);
    process.await_ready(timeout).unwrap();
    process.release().unwrap();
    assert!(process.wait_for_work(timeout).unwrap());
    process.finish().unwrap();
    let outcome = process.wait(timeout).unwrap();
    assert!(outcome.success, "{outcome:?}");
    let result = prepared
        .extract("probe", hunin_runtimes::Limits::default())
        .unwrap();
    assert!(result.capture_complete, "{:?}", result.warnings);
    if kind != RuntimeKind::PHP {
        assert!(
            !result.records.iter().any(|r| {
                r.schema == schema
                    && matches!(
                        r.function.as_deref(),
                        Some("__init__" | "initialize" | "finish")
                    )
            }),
            "recorder setup and export must stay outside the profile"
        );
    }
    let entry = result
        .records
        .iter()
        .find(|r| r.schema == schema && r.function.as_deref() == Some("run"))
        .expect("profiled SDK entry point");
    match kind {
        RuntimeKind::CPython | RuntimeKind::PyPy => assert_eq!(entry.payload["calls"], 1),
        RuntimeKind::CRuby => assert_eq!(entry.payload["event"], "call"),
        RuntimeKind::PHP => {
            assert!(entry.payload["time_10ns"].is_u64());
            assert!(hunin_runtimes::in_work_profile(entry));
            for name in ["Hunin->__construct", "Hunin->finish", "huninWriteReport"] {
                let helper = result
                    .records
                    .iter()
                    .find(|r| r.schema == schema && r.function.as_deref() == Some(name))
                    .expect("retained helper cost");
                assert!(!hunin_runtimes::in_work_profile(helper), "{name}");
            }
        }
        _ => unreachable!(),
    }
    let event = result
        .records
        .iter()
        .find(|r| r.schema == "sdk.event")
        .unwrap();
    assert_eq!(event.payload["name"], "image.bytes");
    assert_eq!(event.payload["value"], 4096);
    let report = result
        .records
        .iter()
        .find(|r| r.schema == "prepared.report")
        .unwrap();
    assert_eq!(report.payload["events"], 1);
    if matches!(kind, RuntimeKind::CPython | RuntimeKind::PyPy) {
        assert_eq!(report.payload["output"]["ok"], true);
    } else {
        assert_eq!(report.payload["output"], true);
    }
}

#[test]
#[ignore = "requires HUNIN_PYTHON and HUNIN_PYPY"]
fn sdk_probes_retain_python_call_counts() {
    for (kind, key) in [
        (RuntimeKind::CPython, "HUNIN_PYTHON"),
        (RuntimeKind::PyPy, "HUNIN_PYPY"),
    ] {
        sdk_capture(kind, key, "python", "python.cprofile-function");
    }
}

#[test]
#[ignore = "requires HUNIN_RUBY"]
fn sdk_probes_retain_ruby_events() {
    sdk_capture(RuntimeKind::CRuby, "HUNIN_RUBY", "ruby", "ruby.event");
}

#[test]
#[ignore = "requires HUNIN_PHP and HUNIN_XDEBUG"]
fn sdk_probes_retain_php_costs() {
    sdk_capture(RuntimeKind::PHP, "HUNIN_PHP", "php", "xdebug.cost");
}
