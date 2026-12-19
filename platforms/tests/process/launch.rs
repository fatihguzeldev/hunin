use hunin_platforms::process::control::{LaunchedProcess, OwnedScope};
use std::{
    process::{Command, Stdio},
    time::Duration,
};

#[test]
fn failed_observation_preserves_stdio_exit_and_single_execution() {
    let area = tempfile::tempdir().unwrap();
    let output = area.path().join("stdout");
    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "echo once; exit 17"]);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/d", "/c", "echo once&exit /b 17"]);
        c
    };
    cmd.stdout(std::fs::File::create(&output).unwrap())
        .stdin(Stdio::null());
    let (mut child, observation) =
        LaunchedProcess::spawn(&mut cmd, OwnedScope::ProcessGroup, Err::<(), _>).unwrap();
    assert_eq!(observation, Err(child.id()));
    assert_eq!(child.wait(Duration::from_secs(5)).unwrap().code(), Some(17));
    assert_eq!(child.poll().unwrap().unwrap().code(), Some(17));
    assert_eq!(std::fs::read_to_string(output).unwrap().trim(), "once");
}

#[test]
fn tool_launch_and_budget_failures_stay_distinct_and_release_capture_files() {
    use hunin_platforms::{process::ErrorKind, tools};
    let directory = tempfile::tempdir().unwrap();
    let run = |cmd: &mut Command| {
        let error = tools::run(cmd, directory.path(), Duration::from_secs(5), 4).unwrap_err();
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
        error.kind
    };
    assert_eq!(
        run(&mut Command::new(directory.path().join("missing-tool"))),
        ErrorKind::MissingTool
    );
    #[cfg(unix)]
    let mut command = Command::new("/bin/sh");
    #[cfg(unix)]
    command.args(["-c", "printf 12345"]);
    #[cfg(windows)]
    let mut command = Command::new("cmd");
    #[cfg(windows)]
    command.args(["/d", "/c", "echo 12345"]);
    assert_eq!(run(&mut command), ErrorKind::LimitExceeded);
}
