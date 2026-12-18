//! keep process creation isolated from in-process lease tests. a child can
//! briefly inherit another thread's open descriptors before exec.
use hunin_core::project::{Error, Project};

#[test]
fn retirement_excludes_other_processes_and_a_crash_releases_the_lease() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    const CHILD: &str = "HUNIN_STORAGE_READER_FIXTURE";
    if let Some(path) = std::env::var_os(CHILD) {
        let binding =
            serde_json::from_str(&std::env::var("HUNIN_STORAGE_BINDING").unwrap()).unwrap();
        let _reader = Project::open_read_only(path, &binding).unwrap();
        println!("lease held");
        std::thread::sleep(std::time::Duration::from_secs(30));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let binding = Project::create(dir.path(), "cross").unwrap().binding();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "retirement_excludes_other_processes_and_a_crash_releases_the_lease",
            "--nocapture",
        ])
        .env(CHILD, dir.path())
        .env(
            "HUNIN_STORAGE_BINDING",
            serde_json::to_string(&binding).unwrap(),
        )
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let reader = BufReader::new(child.stdout.take().unwrap());
    assert!(reader.lines().any(|s| s.unwrap().contains("lease held")));
    let attempt = Project::retire(dir.path(), &binding, 0);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(matches!(
        attempt,
        Err(Error::Conflict(reason)) if reason == "project is in use"
    ));
    Project::retire(dir.path(), &binding, 0).unwrap();
    Project::purge_retired(dir.path(), &binding, 0).unwrap();
}
