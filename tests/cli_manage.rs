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
