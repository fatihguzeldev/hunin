use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{fs, process::Command};
use tempfile::TempDir;

struct FileImport {
    dir: TempDir,
    key: String,
}

impl FileImport {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("evidence");
        Project::create(&root, "demo").unwrap();
        fs::write(
            dir.path().join("config.json"),
            json!({"data_root":root}).to_string(),
        )
        .unwrap();
        fs::write(
            dir.path().join("schemas.json"),
            r#"{"hits":{"$many":{"n":"unsigned"}}}"#,
        )
        .unwrap();
        Self {
            dir,
            key: Project::new_id().unwrap(),
        }
    }
    fn project(&self) -> Project {
        Project::open(self.dir.path().join("evidence"), "demo").unwrap()
    }
    fn invoke(&self, args: &[&str], success: bool) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_hunin"))
            .current_dir(self.dir.path())
            .args(["--config", "config.json", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.success(), success, "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"))
    }
    fn import(&self, content: &str, success: bool) -> Value {
        fs::write(self.dir.path().join("input.json"), content).unwrap();
        self.replay("input.json", success)
    }
    fn replay(&self, path: &str, success: bool) -> Value {
        self.invoke(
            &[
                "import",
                "--file",
                path,
                "--schemas",
                "schemas.json",
                "--request-id",
                &self.key,
            ],
            success,
        )
    }
}

fn rows(n: usize) -> Vec<Value> {
    (0..n)
        .map(|i| json!({"id":i.to_string(),"schema":"hits","subject":"demo","payload":{"n":i}}))
        .collect()
}

#[test]
fn file_import_splits_by_count_and_replays_committed_request() {
    let w = FileImport::new();
    let content = Value::Array(rows(513)).to_string();
    let result = w.import(&content, true);
    let receipt = &result["receipt"];
    assert_eq!(receipt["records"], 513);
    assert_eq!(receipt["deliveries"], 3);
    let project = w.project();
    let revision = project.revision().unwrap();
    assert_eq!(result["view"], revision);
    assert_eq!(w.import(&content, true), result);
    assert_eq!(w.invoke(&["status", &w.key], true), result);
    w.import(&Value::Array(rows(512)).to_string(), false);
    fs::remove_file(w.dir.path().join("input.json")).unwrap();
    assert_eq!(w.replay("input.json", true), result);
    let schemas = w.dir.path().join("schemas.json");
    fs::write(&schemas, r#"{"hits":{"$many":{"n":"string"}}}"#).unwrap();
    assert!(
        w.replay("input.json", false)
            .to_string()
            .contains("conflict")
    );
    fs::remove_file(schemas).unwrap();
    assert_eq!(w.replay("input.json", true), result);
    assert!(
        w.replay("other.json", false)
            .to_string()
            .contains("conflict")
    );
    assert_eq!(w.project().revision().unwrap(), revision);
}

#[test]
fn invalid_tail_is_rejected_before_any_delivery_or_run() {
    let w = FileImport::new();
    let revision = w.project().revision().unwrap();
    let valid = Value::Array(rows(300)).to_string();
    let prefix = valid.strip_suffix(']').unwrap();
    for tail in [
        ",",
        r#",{"id":"0","schema":"hits","subject":"demo","payload":{"n":456}}]"#,
        r#",{"id":"new","schema":"hits","subject":"demo","payload":{"n":false}}]"#,
        r#",{"id":"new","schema":"hits","subject":"demo","payload":{"n":1,"n":2}}]"#,
    ] {
        w.import(&format!("{prefix}{tail}"), false);
        assert_eq!(w.project().revision().unwrap(), revision);
    }
    w.import(&valid, true);
}

#[test]
fn wide_records_split_by_bytes_and_close_with_a_matching_count() {
    let w = FileImport::new();
    fs::write(
        w.dir.path().join("schemas.json"),
        r#"{"hits":{"$many":{"n":"string"}}}"#,
    )
    .unwrap();
    let mut input = rows(72);
    for row in &mut input {
        row["payload"]["n"] = Value::String("r".repeat(60 * 1024));
    }
    let result = w.import(&Value::Array(input).to_string(), true);
    assert_eq!(result["receipt"]["deliveries"], 2);
    let p = w.project();
    let run = p.reference(result["receipt"]["run"].as_str().unwrap());
    let status = p.source(&run, "import").unwrap().status().unwrap();
    assert!(status.ready && status.closed);
    assert_eq!(status.outcome.unwrap()["schemas"]["hits"]["retained"], 72);
}
