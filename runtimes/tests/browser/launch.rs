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
