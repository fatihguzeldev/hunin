use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

struct Cli(tempfile::TempDir);

impl Cli {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cli = Self(dir);
        cli.write("host.json", json!({"data_root":cli.0.path().join("store")}));
        cli.ok(&["project", "create", "renderer"]);
        cli
    }
    fn write(&self, name: &str, v: Value) -> PathBuf {
        let path = self.0.path().join(name);
        fs::write(&path, v.to_string()).unwrap();
        path
    }
    fn invoke(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_hunin"))
            .current_dir(self.0.path())
            .args(["--config", "host.json", "--json"])
            .args(args)
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) -> Value {
        let o = self.invoke(args);
        assert!(o.status.success(), "{args:?}: {o:?}");
        serde_json::from_slice(&o.stdout).unwrap()
    }
}

#[test]
fn review_project_edits_and_purge_only_the_retired_store() {
    let c = Cli::new();
    let original = c.ok(&["project", "show"]);
    assert_eq!(
        c.ok(&["project", "list"])["data"]["projects"][0],
        original["project"]
    );
    c.write("meta.json", json!({"setting":"small"}));
    let rev = original["view"].to_string();
    c.ok(&["project", "edit", "meta.json", "--revision", &rev]);
    assert!(
        !c.invoke(&["project", "edit", "meta.json", "--revision", &rev])
            .status
            .success()
    );
    assert_eq!(
        c.ok(&["project", "show"])["data"]["metadata"]["setting"],
        "small"
    );
    for action in ["rebuild", "advance"] {
        assert_eq!(
            c.ok(&["index", action])["receipt"]["index"]["complete"],
            true
        );
    }
    let storage = c.ok(&["storage"]);
    let rev = storage["data"]["storage"]["revision"].to_string();
    let retired = c.ok(&["project", "retire", "--revision", &rev]);
    c.write("retired.json", retired);
    c.ok(&["project", "create", "renderer"]);
    c.ok(&["project", "purge", "--receipt", "retired.json"]);
    assert_ne!(c.ok(&["project", "show"])["project"], original["project"]);
}

#[test]
fn reopen_project_knowledge_across_cli_sessions() {
    let c = Cli::new();
    let created = c.ok(&["investigation", "create", "preview"]);
    let home = created["receipt"]["investigation"].as_str().unwrap();
    let list = c.ok(&["investigation", "list"]);
    assert_eq!(list["data"]["items"][0]["ref"]["id"], home);
    let question = c.ok(&["question", "is it reused?", "--investigation", home]);
    let q = &question["receipt"]["entries"][0]["id"];
    let reopened = c.ok(&["investigation", "open", home, "--section", "questions"]);
    assert!(reopened.to_string().contains(q.as_str().unwrap()));
    let note = c.ok(&["note", "the fixture is warm", "--selector", "test=cache"]);
    let n = note["receipt"]["entries"][0]["id"].as_str().unwrap();
    c.ok(&[
        "claim",
        "can be reused",
        "--basis",
        "interpretation",
        "--supports",
        n,
    ]);
    assert!(
        !c.invoke(&[
            "decision",
            "reuse",
            "--state",
            "accepted",
            "--investigation",
            home
        ])
        .status
        .success()
    );
    c.ok(&[
        "decision",
        "reuse",
        "--state",
        "accepted",
        "--investigation",
        home,
        "--reason",
        "warm fixture",
    ]);
    c.write("snapshot.json",json!({"subject":{"kind":"test","key":"export"},"point":"target","facts":[],"missing":[{"key":"input","reason":"absent"}]}));
    c.ok(&["snapshot", "snapshot.json"]);
    c.ok(&["artifact", "snapshot.json", "--format", "application/json"]);
}

#[test]
fn changing_a_method_requires_the_reviewed_definition() {
    let c = Cli::new();
    let method = json!({
        "format":"measurement/1","key":"cache.clear","operation":"clear",
        "driver":{"kind":"probe","name":"fixture","version":"1","collector":"metrics"},
        "cases":{"fixed":{"expected":{}}},"controls":[],"variables":[],"quantities":{},
        "schemas":{"cache_retention":{"cache":"string"}},"checks":[]
    });
    c.write("method.json", method);
    let saved = c.ok(&["method", "register", "method.json"]);
    let head = saved["receipt"]["entries"][0]["id"].as_str().unwrap();
    let list = c.ok(&["method", "list"]);
    assert_eq!(list["data"]["items"][0]["ref"]["id"], head);
    let opened = c.ok(&["method", "show", "cache.clear"]);
    assert_eq!(
        opened["data"]["original"]["body"]["definition"]["key"],
        "cache.clear"
    );
    assert!(
        !c.invoke(&["method", "register", "method.json"])
            .status
            .success()
    );
    c.ok(&["method", "retire", "cache.clear", "--previous", head]);
    assert!(
        !c.invoke(&["method", "show", "cache.clear"])
            .status
            .success()
    );
}
