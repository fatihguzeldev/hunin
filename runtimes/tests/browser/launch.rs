use super::*;

#[test]
#[ignore = "requires HUNIN_NODE; does not launch a browser"]
fn failed_browser_start_closes_control_input_and_exits_with_diagnostics() {
    use hunin_core::execution::PreparedProcess;
    let area = tempfile::tempdir().unwrap();
    let node = std::path::PathBuf::from(std::env::var_os("HUNIN_NODE").unwrap());
    let mut prepared = browser::prepare(
        browser::BrowserKind::Chromium,
        &node,
        &node,
        None,
        &node,
        area.path(),
    )
    .unwrap();
    prepared.launch.args[1] = "unknown-browser".into();
    let mut process = PreparedProcess::spawn(&prepared.launch).unwrap();
    let start = std::time::Instant::now();
    let error = process
        .await_start(std::time::Duration::from_secs(3))
        .unwrap_err();
    assert!(error.to_string().contains("unsupported browser collector"));
    let outcome = process
        .cancel(
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(1),
        )
        .unwrap();
    assert_eq!(outcome.exit_code, Some(1));
    assert!(!outcome.cleanup_pending);
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
}

#[test]
fn only_supported_browsers_can_be_selected_and_only_their_helper_is_staged() {
    let binary = std::env::current_exe().unwrap();
    for name in ["chromium", "firefox", "safari"] {
        let kind = serde_json::from_value::<browser::BrowserKind>(json!(name));
        if name == "safari" && !cfg!(target_os = "macos") {
            assert!(kind.is_err());
            continue;
        }
        let area = tempfile::tempdir().unwrap();
        let prepared = browser::prepare(
            kind.unwrap(),
            &binary,
            &binary,
            Some(&binary),
            &binary,
            area.path(),
        )
        .unwrap();
        assert_eq!(
            prepared.launch.environment["HUNIN_CONTROL_PROTOCOL"],
            "nonce-start-lines"
        );
        for helper in ["chromium", "firefox", "safari"] {
            assert_eq!(
                area.path().join(format!("browser/{helper}.cjs")).is_file(),
                helper == name
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn cancelled_safari_preparation_never_starts_the_compiler_or_publishes_scripts() {
    let binary = std::env::current_exe().unwrap();
    let area = tempfile::tempdir().unwrap();
    let mut prepared = browser::prepare(
        browser::BrowserKind::Safari,
        &binary,
        &binary,
        Some(&binary),
        &binary,
        area.path(),
    )
    .unwrap();
    let stop = std::sync::atomic::AtomicBool::new(true);
    let error = prepared
        .instrument_safari_script(
            &binary,
            &area.path().join("unused-compiler"),
            area.path(),
            Some(&stop),
        )
        .unwrap_err();
    assert!(error.to_string().contains("cancelled preparation"));
    assert!(!area.path().join("safari-scripts.json").exists());
    assert!(!area.path().join("safari-script-0.js").exists());
}

#[test]
fn project_bundle_is_bounded_and_requires_a_supported_page() {
    let binary = std::env::current_exe().unwrap();
    let area = tempfile::tempdir().unwrap();
    let mut browser = browser::prepare(
        browser::BrowserKind::Chromium,
        &binary,
        &binary,
        None,
        &binary,
        area.path(),
    )
    .unwrap();
    let script = area.path().join("bundle.js");
    for bytes in [vec![0xff], vec![b' '; 512 * 1024 + 1]] {
        std::fs::write(&script, bytes).unwrap();
        assert!(browser.configure_project(&script).is_err());
    }
    assert!(!area.path().join("project.js").exists());
    #[cfg(target_os = "macos")]
    {
        let area = tempfile::tempdir().unwrap();
        let mut safari = browser::prepare(
            browser::BrowserKind::Safari,
            &binary,
            &binary,
            Some(&binary),
            &binary,
            area.path(),
        )
        .unwrap();
        std::fs::write(&script, "globalThis.value = 42").unwrap();
        assert!(safari.configure_project(&script).is_err());
    }
}

#[test]
#[ignore = "requires node, headless chromium, firefox and geckodriver"]
fn headless_probes_load_an_external_bundle_once_before_run() {
    use browser::BrowserKind;
    use hunin_core::execution::PreparedProcess;
    use hunin_runtimes::sdk;
    use std::{fs, path::PathBuf, time::Duration};
    let env = |key: &str| PathBuf::from(std::env::var_os(key).expect(key));
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("probe");
    sdk::scaffold("browser", &workspace).unwrap();
    let (name, sample) = sdk::example("browser").unwrap();
    let probe = workspace.join(name);
    let html = fs::read_to_string(&probe).unwrap().replace(sample,
        "export function run(h) { h.measure('answer', globalThis.answer()); return globalThis.calls; }");
    fs::write(&probe, &html).unwrap();
    let script = root.path().join("application bundle.js");
    let source = "globalThis.calls = (globalThis.calls || 0) + 1; globalThis.answer = () => 42;";
    fs::write(&script, source).unwrap();
    for (kind, key) in [
        (BrowserKind::Chromium, "HUNIN_CHROMIUM"),
        (BrowserKind::Firefox, "HUNIN_FIREFOX"),
    ] {
        let area = tempfile::tempdir().unwrap();
        let driver = (kind == BrowserKind::Firefox).then(|| env("HUNIN_GECKODRIVER"));
        let mut prepared = browser::prepare(
            kind,
            &env(key),
            &env("HUNIN_NODE"),
            driver.as_deref(),
            &probe,
            area.path(),
        )
        .unwrap();
        prepared.sdk_output = true;
        prepared.configure_project(&script).unwrap();
        let mut child = PreparedProcess::spawn(&prepared.launch).unwrap();
        let timeout = Duration::from_secs(60);
        child.await_ready(timeout).unwrap();
        child.release().unwrap();
        assert!(child.wait_for_work(timeout).unwrap());
        child.finish().unwrap();
        let outcome = child.wait(timeout).unwrap();
        assert!(
            outcome.success,
            "{outcome:?} {:?}",
            fs::read_to_string(&prepared.report_path)
        );
        let result = prepared.extract("target", Limits::profile()).unwrap();
        let rows = &result.collection.records;
        let event = rows.iter().find(|r| r.schema == "sdk.event").unwrap();
        assert_eq!(event.payload["value"], 42);
        let report = rows.iter().find(|r| r.schema == "prepared.report").unwrap();
        assert_eq!(report.payload["output"], 1);
    }
    assert_eq!(fs::read_to_string(&script).unwrap(), source);
    assert_eq!(fs::read_to_string(&probe).unwrap(), html);
}
