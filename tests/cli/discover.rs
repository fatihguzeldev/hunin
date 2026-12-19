use serde_json::{Value, json};
use std::{fs, process::Command};

#[test]
fn doctor_and_ps_inspect_without_creating_host_state() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("host.json");
    let data = root.path().join("private");
    fs::write(&config,json!({
        "data_root":data,"runtimes":{"python":std::env::current_exe().unwrap(),"node":root.path().join("missing")}
    }).to_string()).unwrap();
    let run = |args: &[&str]| {
        let reply = Command::new(env!("CARGO_BIN_EXE_hunin"))
            .arg("--config")
            .arg(&config)
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        let body: Value =
            serde_json::from_slice(&reply.stdout).unwrap_or_else(|_| panic!("{reply:?}"));
        (reply.status.success(), body)
    };
    let (ok, host) = run(&["doctor", "--require", "python"]);
    assert!(ok, "{host}");
    assert_eq!(
        host["tools"]["python"]["path"],
        json!(std::env::current_exe().unwrap())
    );
    assert!(host["tools"]["node"]["issue"].is_string());
    assert!(!run(&["doctor", "--require", "node"]).0);
    let (ok, ps) = run(&["ps", "--pid", &std::process::id().to_string()]);
    assert!(ok, "{ps}");
    assert_eq!(ps["processes"][0]["pid"], std::process::id());
    assert!(ps["processes"][0]["start_identity"].is_string());
    assert!(!data.exists());
}
