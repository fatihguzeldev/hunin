#[cfg(unix)]
#[test]
fn prepared_extraction_rejects_symlinks_and_fifos_without_following_or_blocking() {
    use hunin_runtimes::{Limits, RuntimeKind, prepare};
    use std::{ffi::CString, fs, os::unix::fs::symlink, path::PathBuf};
    let directory = tempfile::tempdir().unwrap();
    let workload =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/preview/preview.py");
    let prepared = prepare(
        RuntimeKind::CPython,
        std::path::Path::new("/usr/bin/true"),
        &workload,
        directory.path(),
    )
    .unwrap();
    let other = tempfile::NamedTempFile::new().unwrap();
    fs::write(other.path(), b"{}").unwrap();
    symlink(other.path(), &prepared.profile_path).unwrap();
    assert!(prepared.extract("p", Limits::default()).is_err());
    fs::remove_file(&prepared.profile_path).unwrap();
    let path = CString::new(prepared.profile_path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let start = std::time::Instant::now();
    assert!(prepared.extract("p", Limits::default()).is_err());
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn target_configuration_preserves_collector_environment_and_lifecycle_ownership() {
    use hunin_core::execution::PreparedLaunch;
    use hunin_runtimes::{PreparedRuntime, RuntimeKind};
    use std::{collections::BTreeMap, path::PathBuf};
    let make = || PreparedRuntime {
        sdk_output: false,
        kind: RuntimeKind::Node,
        profile_path: PathBuf::from("profile"),
        report_path: PathBuf::from("report"),
        artifact_lease: None,
        cache_status: None,
        compiled_source_sha256: None,
        launch: PreparedLaunch {
            program: PathBuf::from("runtime"),
            args: vec![],
            directory: PathBuf::from("area"),
            environment: BTreeMap::from([
                ("TMPDIR".into(), "owned-temp".into()),
                ("XDEBUG_MODE".into(), "profile".into()),
            ]),
            stdout_limit: 1024,
        },
    };
    for (key, value) in [
        ("TMPDIR", "elsewhere"),
        ("XDEBUG_MODE", "off"),
        ("HUNIN_FINALIZE_GATE", "0"),
        ("HUNIN_CONTROL_PROTOCOL", "caller-supplied"),
        ("HUNIN_CONTROL_TOKEN", "caller-supplied"),
        ("hunin_control_token", "caller-supplied"),
    ] {
        let mut prepared = make();
        let before = prepared.launch.environment.clone();
        assert!(
            prepared
                .configure(&BTreeMap::from([(key.into(), value.into())]), &[], &[])
                .is_err()
        );
        assert_eq!(prepared.launch.environment, before);
    }
    let mut prepared = make();
    prepared
        .configure(
            &BTreeMap::from([
                ("PREVIEW_INPUT".into(), "selected-assets".into()),
                ("TMPDIR".into(), "owned-temp".into()),
            ]),
            &[],
            &[],
        )
        .unwrap();
    assert_eq!(
        prepared.launch.environment["PREVIEW_INPUT"],
        "selected-assets"
    );
    assert_eq!(prepared.launch.environment["TMPDIR"], "owned-temp");
    #[cfg(windows)]
    {
        let mut prepared = make();
        assert!(
            prepared
                .configure(
                    &BTreeMap::from([("tmpdir".into(), "elsewhere".into())]),
                    &[],
                    &[]
                )
                .is_err()
        );
    }
}

#[cfg(unix)]
#[test]
fn interpreted_preparation_requests_factory_owned_nonce_control() {
    use hunin_runtimes::{RuntimeKind, prepare};
    use std::path::{Path, PathBuf};
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/preview");
    for (kind, fixture) in [
        (RuntimeKind::Node, "preview.cjs"),
        (RuntimeKind::Deno, "preview.cjs"),
        (RuntimeKind::Bun, "preview.cjs"),
        (RuntimeKind::CPython, "preview.py"),
        (RuntimeKind::PyPy, "preview.py"),
        (RuntimeKind::CRuby, "preview.rb"),
    ] {
        let area = tempfile::tempdir().unwrap();
        let prepared = prepare(
            kind,
            Path::new("/usr/bin/true"),
            &fixtures.join(fixture),
            area.path(),
        )
        .unwrap();
        assert_eq!(
            prepared.launch.environment["HUNIN_CONTROL_PROTOCOL"],
            "nonce-start-lines"
        );
        assert!(
            !prepared
                .launch
                .environment
                .contains_key("HUNIN_CONTROL_TOKEN")
        );
        if kind == RuntimeKind::Deno {
            assert!(
                prepared
                    .launch
                    .args
                    .iter()
                    .any(|arg| arg.starts_with("--allow-env=")
                        && arg.contains("HUNIN_CONTROL_TOKEN"))
            );
        }
    }
}

#[test]
fn sdk_events_follow_the_prepared_collector_regardless_of_target_environment() {
    use hunin_runtimes::{PreparedRuntime, RuntimeKind, prepare, sdk};

    let binary = std::env::current_exe().unwrap();
    let has_events =
        |runtime: &PreparedRuntime| runtime.schemas().iter().any(|s| s.name == "sdk.event");
    let area = tempfile::tempdir().unwrap();
    let mut plain = prepare(RuntimeKind::Node, &binary, &binary, area.path()).unwrap();
    plain
        .configure(&[("HUNIN_SDK_V1".into(), "1".into())].into(), &[], &[])
        .unwrap();
    assert!(!has_events(&plain));

    for kind in [sdk::Runtime::Node, sdk::Runtime::Python] {
        let area = tempfile::tempdir().unwrap();
        let profile = sdk::prepare_profile(kind, &binary, &binary, area.path()).unwrap();
        assert!(has_events(&profile));
        assert!(!profile.launch.environment.contains_key("HUNIN_SDK_V1"));
    }
}

#[test]
fn a_request_helper_collision_preserves_existing_files_and_allows_retry() {
    use hunin_runtimes::{RuntimeKind, prepare};
    use std::collections::BTreeMap;

    let area = tempfile::tempdir().unwrap();
    let binary = std::env::current_exe().unwrap();
    let mut runtime = prepare(RuntimeKind::Node, &binary, &binary, area.path()).unwrap();
    let environment = BTreeMap::from([("HUNIN_HTTP_REQUESTS".into(), "1".into())]);
    let requests = area.path().join("requests.cjs");
    let callsite = area.path().join("callsite.cjs");
    std::fs::write(&callsite, "existing").unwrap();
    let before = runtime.launch.environment.clone();
    let arguments = runtime.launch.args.clone();
    assert!(runtime.configure(&environment, &[], &[]).is_err());
    assert_eq!(runtime.launch.environment, before);
    assert_eq!(runtime.launch.args, arguments);
    assert_eq!(std::fs::read(&callsite).unwrap(), b"existing");
    assert!(!requests.exists());

    std::fs::remove_file(&callsite).unwrap();
    runtime.configure(&environment, &[], &[]).unwrap();
    runtime.configure(&environment, &[], &[]).unwrap();
    assert!(requests.is_file() && callsite.is_file());
    assert_eq!(&runtime.launch.args[arguments.len()..], ["--http"]);
    assert!(
        runtime
            .schemas()
            .iter()
            .any(|s| s.name == "node.http.request")
    );
}
