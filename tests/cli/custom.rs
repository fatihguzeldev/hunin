use super::{python, stdio};
use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

#[test]
fn select_a_project_once_and_reuse_the_external_script_across_clients() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = Project::create(root, "test").unwrap();
    let host = root.join("host.json");
    fs::write(
        &host,
        json!({"data_root":root,"runtimes":{"python":python::executable()}}).to_string(),
    )
    .unwrap();
    let checkout = root.join("app with spaces");
    for component in ["api", "worker"] {
        let dir = checkout.join(component);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("pyproject.toml"), "").unwrap();
        fs::write(
            dir.join("src/images.py"),
            "raise AssertionError('wrong component')",
        )
        .unwrap();
    }
    let worker = checkout.join("worker");
    let module = worker.join("src/images.py");
    fs::write(&module, "def resize(image): return image * 2").unwrap();
    fs::write(worker.join("photo.txt"), "abc").unwrap();
    fs::write(
        root.join("context.json"),
        json!({
            "root": "app with spaces", "inputs": ["photo.txt"],
            "modules": {"images":"src/images.py"}, "env":["IMAGE_MODE"]
        })
        .to_string(),
    )
    .unwrap();
    let command = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hunin"));
        cmd.current_dir(root)
            .arg("--config")
            .arg(&host)
            .args(args)
            .env("IMAGE_MODE", "test setting");
        cmd
    };
    let ok = |args: &[&str]| -> Value {
        let out = command(args).arg("--json").output().unwrap();
        assert!(out.status.success(), "{args:?} {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let init = [
        "custom",
        "init",
        "python",
        "resize",
        "--context",
        "context.json",
    ];
    let missing = command(&init).arg("--json").output().unwrap();
    assert!(!missing.status.success());
    let reply: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(reply["status"], "incomplete", "{reply}");
    assert_eq!(reply["data"]["choices"]["target"], json!(["api", "worker"]));
    let human = command(&init).output().unwrap();
    assert!(!human.status.success());
    assert!(
        String::from_utf8_lossy(&human.stdout).contains("--target worker"),
        "{human:?}"
    );
    let key = Project::new_id().unwrap();
    let mut selected = init.to_vec();
    selected.extend(["--target", "worker", "--request-id", &key]);
    let staged = ok(&selected);
    assert_eq!(staged["status"], "committed", "{staged}");
    assert_eq!(
        staged["data"]["workspace"],
        ok(&selected)["data"]["workspace"]
    );
    let workspace = Path::new(staged["data"]["path"].as_str().unwrap());
    assert!(
        !workspace
            .canonicalize()
            .unwrap()
            .starts_with(checkout.canonicalize().unwrap())
    );
    let probe = workspace.join("probe.py");
    let starts = root.join("starts");
    fs::write(
        &probe,
        format!(
            r#"from images import resize
import os
from pathlib import Path

def run(h):
    assert os.environ["IMAGE_MODE"] == "test setting"
    with open({}, "a") as f:
        f.write("x")
    h.measure("output_size", len(resize(Path("photo.txt").read_bytes())), "bytes")
    return True
"#,
            json!(starts)
        ),
    )
    .unwrap();
    let plan = ok(&["custom", "plan", "resize"]);
    assert_eq!(plan["status"], "complete", "{plan}");
    assert!(!starts.exists());
    let key = Project::new_id().unwrap();
    let digest = plan["next"]["arguments"]["intent"]["digest"]
        .as_str()
        .unwrap();
    let args = [
        "custom",
        "run",
        "resize",
        "--plan-digest",
        digest,
        "--request-id",
        &key,
    ];
    let first = ok(&args);
    assert_eq!(first["phase"], "succeeded", "{first}");
    let metric = &first["data"]["measurements"]["events"][0]["measurement"];
    assert_eq!(metric["name"], "output_size", "{first}");
    assert_eq!(metric["value"].as_f64(), Some(6.0));
    assert!(!first.to_string().contains("test setting"));
    fs::write(&module, "def resize(image): return image * 3").unwrap();
    let stale = command(&args[..5]).output().unwrap();
    assert!(!stale.status.success(), "{stale:?}");
    let mut mcp = stdio::cli();
    mcp.arg(&host).env("IMAGE_MODE", "test setting");
    let response = stdio::call(
        mcp,
        "hunin_plan",
        &json!({"project":project.binding(),"verify_inputs":true,"details":{"custom":"resize"}}),
    );
    let remote: Value =
        serde_json::from_str(response["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(remote["status"], "complete", "{remote}");
    assert_eq!(ok(&args)["receipt"]["run"], first["receipt"]["run"]);
    assert_eq!(fs::read_to_string(&starts).unwrap(), "x");
    let changed = command(&args[..3]).output().unwrap();
    let output = String::from_utf8(changed.stdout.clone()).unwrap();
    assert!(
        changed.status.success() && output.contains("output_size  9"),
        "{changed:?}"
    );
    assert_eq!(fs::read_to_string(&starts).unwrap(), "xx");
    assert_eq!(fs::read_dir(&checkout).unwrap().count(), 2);
    assert_eq!(fs::read_dir(worker.join("src")).unwrap().count(), 1);
    assert_eq!(fs::read_dir(worker).unwrap().count(), 3);
}

#[test]
fn revise_the_checkout_even_when_the_old_directory_is_gone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    Project::create(root, "test").unwrap();
    let config = root.join("host.json");
    fs::write(
        &config,
        json!({"data_root":root, "runtimes":{"python":python::executable()}}).to_string(),
    )
    .unwrap();
    let command = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hunin"));
        cmd.current_dir(root)
            .arg("--config")
            .arg(&config)
            .arg("custom")
            .args(args);
        cmd
    };
    let invoke = |args: &[&str]| command(args).arg("--json").output().unwrap();
    let ok = |args: &[&str]| -> Value {
        let out = invoke(args);
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    fs::create_dir(root.join("before")).unwrap();
    let init = ok(&["init", "python", "resize", "--root", "before"]);
    assert_eq!(ok(&["list"])["data"]["custom"], json!(["resize"]));
    let revision = ok(&["plan", "resize"]);
    let previous = revision["data"]["revision"].as_str().unwrap();
    fs::rename(root.join("before"), root.join("after")).unwrap();
    let missing = command(&["plan", "resize"]).output().unwrap();
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stdout).contains(&format!(
            "hunin custom configure resize --context FILE --revision {previous}"
        )),
        "{missing:?}"
    );
    fs::write(root.join("checkout.json"), r#"{"root":"after"}"#).unwrap();
    let key = Project::new_id().unwrap();
    let args = [
        "configure",
        "resize",
        "--context",
        "checkout.json",
        "--revision",
        previous,
        "--request-id",
        &key,
    ];
    let updated = ok(&args);
    assert_eq!(updated["status"], "committed", "{updated}");
    assert_eq!(updated["data"]["revision"], ok(&args)["data"]["revision"]);
    assert!(!invoke(&args[..6]).status.success());
    let plan = ok(&["plan", "resize"]);
    assert_eq!(plan["data"]["workspace"], init["data"]["workspace"]);
    assert_ne!(plan["data"]["revision"], previous);
    assert_eq!(plan["data"]["revision"], updated["data"]["revision"]);
    fs::rename(root.join("after"), root.join("again")).unwrap();
    fs::write(root.join("checkout.json"), r#"{"root":"again"}"#).unwrap();
    assert_eq!(ok(&args[..4])["status"], "committed");
    assert_eq!(ok(&["plan", "resize"])["status"], "complete");
}
