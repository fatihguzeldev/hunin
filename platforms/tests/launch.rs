use hunin_platforms::native::control::{LaunchedProcess, OwnedScope};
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
        LaunchedProcess::spawn(&mut cmd, OwnedScope::ProcessGroup, |pid| Err::<(), _>(pid))
            .unwrap();
    assert_eq!(observation, Err(child.id()));
    assert_eq!(child.wait(Duration::from_secs(5)).unwrap().code(), Some(17));
    assert_eq!(child.poll().unwrap().unwrap().code(), Some(17));
    assert_eq!(std::fs::read_to_string(output).unwrap().trim(), "once");
}
