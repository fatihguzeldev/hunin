use std::{path::PathBuf, process::Command, time::Duration};
#[test]
#[ignore = "requires selected Node for browser helper lifecycle controls; no browser is launched"]
fn browser_launch_and_shutdown_controls() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let area = tempfile::tempdir().unwrap();
    let output = hunin_platforms::tools::run(
        Command::new(std::env::var_os("HUNIN_NODE").expect("selected Node"))
            .arg(root.join("tests/node/browser-control.cjs")),
        area.path(),
        Duration::from_secs(5),
        65536,
    )
    .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        output.stdout,
        output.stderr
    );
}
