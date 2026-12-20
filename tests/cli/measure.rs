use super::{python, stdio};
use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Output},
};
use tempfile::TempDir;

struct Workspace(TempDir);
impl Workspace {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        Project::create(root, "test").unwrap();
        fs::write(root.join("host.json"),json!({"data_root":root,"project":"test","producers":{"profile":{
            "capture":"python","executable":python::executable(),"workload":root.join("prepared.py")
        }}}).to_string()).unwrap();
        Self(dir)
    }
    fn cli(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hunin"));
        command
            .current_dir(self.0.path())
            .arg("--config")
            .arg(self.0.path().join("host.json"));
        command
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.cli();
        command.arg("--json").args(args);
        command
    }
    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }
    fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn write(&self, file: &str, data: &str) {
        fs::write(self.0.path().join(file), data).unwrap()
    }
}

#[test]
fn python_record_replays_across_cli_and_mcp_and_detects_changed_inputs() {
    let w = Workspace::new();
    w.write(
        "work.py",
        "import sys\nwith open('starts', 'a') as f: f.write(sys.argv[1])\n",
    );
    let executable = python::executable();
    let mut args = [
        "plan",
        "--runtime",
        "python",
        "--input",
        "fixture",
        "--",
        executable.to_str().unwrap(),
        "work.py",
        "started",
    ];
    let plan = w.ok(&args);
    assert_eq!(plan["data"]["effects"]["runs"], 1);
    let starts = w.0.path().join("starts");
    assert!(!starts.exists());
    args[0] = "record";
    let key = Project::new_id().unwrap();
    let mut submit = vec!["--request-id", &key];
    submit.extend(args);
    let reply = w.ok(&submit);
    assert_eq!(reply["phase"], "succeeded", "{reply}");
    assert_eq!(reply["receipt"]["request_id"], key);
    assert_eq!(reply["data"]["collection_complete"], true);
    let run = &reply["receipt"]["run"];
    assert!(run.is_string());
    let mut cmd = stdio::cli();
    cmd.arg(w.0.path().join("host.json"));
    let mcp = stdio::call(cmd, "hunin_open", &json!({"lookup":{"request_id":key}}));
    let result: Value = serde_json::from_str(mcp["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["receipt"]["run"], *run, "{result}");
    let again = w.ok(&submit);
    assert_eq!(again["receipt"]["run"], *run);
    w.write("work.py", "raise Exception('unexpected')");
    assert!(!w.run(&submit).status.success());
    fs::remove_file(w.0.path().join("work.py")).unwrap();
    assert_eq!(w.ok(&submit), reply);
    *submit.last_mut().unwrap() = "different";
    let conflict = w.run(&submit);
    assert!(!conflict.status.success());
    assert!(
        String::from_utf8_lossy(&conflict.stdout).contains("conflict"),
        "{conflict:?}"
    );
    assert_eq!(fs::read_to_string(starts).unwrap(), "started");
}

#[test]
fn a_retained_bare_command_survives_path_loss_but_not_a_replacement() {
    let w = Workspace::new();
    let key = Project::new_id().unwrap();
    let python = python::executable();
    let name = python.file_name().unwrap().to_str().unwrap();
    w.write("script.py", "with open('starts','a') as f: f.write('x')");
    let args = [
        "record",
        "--request-id",
        &key,
        "--runtime",
        "python",
        "--",
        name,
        "script.py",
    ];
    let original = w
        .command(&args)
        .env("PATH", python.parent().unwrap())
        .output()
        .unwrap();
    assert!(original.status.success(), "{original:?}");
    let without_path = || w.command(&args).env_remove("PATH").output().unwrap();
    let replay = without_path();
    assert!(replay.status.success(), "{replay:?}");
    assert_eq!(original.stdout, replay.stdout);
    w.write(name, "replacement");
    let changed = w.command(&args).env("PATH", w.0.path()).output().unwrap();
    assert!(!changed.status.success());
    w.write("script.py", "changed");
    assert!(!without_path().status.success());
    assert_eq!(fs::read_to_string(w.0.path().join("starts")).unwrap(), "x");
}

#[test]
fn attach_observes_a_borrowed_process_and_rejects_an_imprecise_schedule() {
    let w = Workspace::new();
    let pid = std::process::id().to_string();
    let mut args = ["attach", &pid, "--duration", "40ms", "--interval", "20ms"];
    let observed = w.ok(&args);
    assert_eq!(observed["data"]["ownership"], "borrowed");
    assert_eq!(observed["data"]["series_count"], 3);
    for key in ["resident", "cpu"] {
        assert_eq!(observed["observations"][key]["coverage"], "observed");
    }
    let human = w.cli().args(args).output().unwrap();
    let text = String::from_utf8(human.stdout).unwrap();
    for expected in ["cpu time", "resident memory", "peak observed", "3"] {
        assert!(text.contains(expected), "{text}");
    }
    args[3] = "41ms";
    assert!(!w.run(&args).status.success());
}

#[test]
fn a_bound_method_admits_repetitions_once_and_stops_at_changed_files() {
    let w = Workspace::new();
    w.write("prepared.py", "def run(): return sum(range(500))\n");
    let method = json!({"format":"measurement/1","key":"profile","operation":"measure",
        "cases":{"sample":{"expected":{}}},"controls":[],"variables":[],"checks":[],
        "driver":{"kind":"capture","name":"profile","version":"1"},
        "quantities":{"rows":{"source":"profile","schema":"python.cprofile","version":2,"derive":"count","where":{},"unit":"count","population":"profile metadata","boundary":"session"}}});
    w.write("method.json", &method.to_string());
    w.ok(&["method", "register", "method.json"]);
    let bind = [
        "bind",
        "profile",
        "--case",
        "sample",
        "--producer",
        "profile",
    ];
    let original = w.ok(&bind);
    let key = Project::new_id().unwrap();
    let args = [
        "measure",
        "profile",
        "--case",
        "sample",
        "--repeat",
        "2",
        "--request-id",
        &key,
    ];
    let result = w.ok(&args);
    assert_eq!(result["phase"], "succeeded", "{result}");
    let trials = result["data"]["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 2);
    assert!(trials[0]["run"].is_string());
    assert_ne!(trials[0]["run"], trials[1]["run"]);
    assert_eq!(w.ok(&args)["data"]["trials"], result["data"]["trials"]);
    w.write("prepared.py", "def run(): return 2\n");
    assert!(!w.run(&args[..6]).status.success());
    let replacement = w.ok(&bind);
    let first = &original["receipt"]["binding_revision"];
    let second = &replacement["receipt"]["binding_revision"];
    assert_ne!(first, second);
    let ambiguous = w.run(&args[..4]);
    assert!(!ambiguous.status.success());
    let response: Value = serde_json::from_slice(&ambiguous.stdout).unwrap();
    let choices = response["data"]["choices"]["binding_revision"]
        .as_array()
        .unwrap();
    assert!(choices.contains(first) && choices.contains(second));
    let human = w.cli().args(&args[..4]).output().unwrap();
    assert!(!human.status.success());
    let text = String::from_utf8(human.stdout).unwrap();
    for id in [first, second] {
        let revision = id.as_str().unwrap();
        assert!(
            text.contains(&format!("--binding-revision {revision} · profile")),
            "{text}"
        );
    }
    let plan = w.ok(&[
        "plan",
        "--method",
        "profile",
        "--case",
        "sample",
        "--binding-revision",
        second.as_str().unwrap(),
    ]);
    assert_eq!(
        plan["next"]["arguments"]["intent"]["binding_revision"],
        *second
    );
    let run = |binding: &Value| {
        w.run(&[
            "measure",
            "profile",
            "--case",
            "sample",
            "--binding-revision",
            binding.as_str().unwrap(),
        ])
    };
    assert!(!run(first).status.success());
    let updated = run(second);
    assert!(updated.status.success(), "{updated:?}");
}

#[test]
fn import_uses_a_retained_artifact() {
    let w = Workspace::new();
    w.write(
        "rows.json",
        r#"[{"id":"row","schema":"event","subject":"test","payload":{"item":"thing"}}]"#,
    );
    w.write("schemas.json", r#"{"event":{"$many":{"item":"string"}}}"#);
    let receipt = w.ok(&["artifact", "rows.json", "--format", "hunin.records/1"]);
    let id = receipt["receipt"]["entries"][0]["id"].as_str().unwrap();
    fs::remove_file(w.0.path().join("rows.json")).unwrap();
    let result = w.ok(&["import", id, "--schemas", "schemas.json"]);
    assert_eq!(result["phase"], "succeeded", "{result}");
}

#[test]
fn plan_and_record_share_the_selected_directory_and_checked_inputs() {
    let w = Workspace::new();
    fs::create_dir(w.0.path().join("worker")).unwrap();
    w.write("worker/photo.txt", "fixture");
    w.write("photo.txt", "wrong file");
    w.write(
        "context.json",
        r#"{"target":"worker","inputs":["photo.txt"]}"#,
    );
    w.write(
        "worker.py",
        r#"from pathlib import Path
assert Path("photo.txt").read_text() == "fixture"
Path("finished").write_text("done")
"#,
    );
    let python = python::executable();
    let mut args = [
        "plan",
        "--context",
        "context.json",
        "--runtime",
        "python",
        "--",
        python.to_str().unwrap(),
        "worker.py",
    ];
    let preview = w.ok(&args);
    assert_eq!(preview["status"], "complete", "{preview}");
    let output = w.0.path().join("worker/finished");
    assert!(!output.exists());
    args[0] = "record";
    let report = w.ok(&args);
    assert_eq!(report["phase"], "succeeded", "{report}");
    assert_eq!(fs::read_to_string(&output).unwrap(), "done");
    assert!(!w.0.path().join("finished").exists());
    fs::remove_file(output).unwrap();
    fs::remove_file(w.0.path().join("worker/photo.txt")).unwrap();
    for command in ["record", "plan"] {
        args[0] = command;
        assert!(!w.run(&args).status.success());
    }
}
