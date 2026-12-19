use super::{isolated, stdio};
use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{fs, process::Command};

fn projects(cmd: Command) -> Value {
    let reply = stdio::call(cmd, "hunin_find", &json!({"catalog":"projects"}));
    let result: Value =
        serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["status"], "complete", "{result}");
    result["data"]["projects"].clone()
}

#[test]
fn explicit_settings_override_environment_then_user_defaults() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let default = home.join(".config/hunin/config.json");
    fs::create_dir_all(default.parent().unwrap()).unwrap();
    let env = home.join("env.json");
    let explicit = home.join("explicit.json");
    for (name, path) in [
        ("default", &default),
        ("env", &env),
        ("explicit", &explicit),
    ] {
        let root = home.join(name);
        let project = Project::create(&root, name).unwrap();
        Project::create(&root, "other").unwrap();
        fs::write(path, json!({"data_root":root,"project":name}).to_string()).unwrap();
        let mut cmd = isolated(home);
        if path != &default {
            cmd.env("HUNIN_CONFIG", &env);
        }
        if path == &explicit {
            cmd.arg(path);
        }
        assert_eq!(projects(cmd), json!([project.binding()]));
    }
    let mut legacy = Command::new(env!("CARGO_BIN_EXE_hunin-mcp"));
    legacy
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("HUNIN_CONFIG");
    fs::remove_file(default).unwrap();
    assert_eq!(projects(legacy), json!([]));
    assert!(!home.join(".hunin").exists());
}

#[test]
fn broken_or_legacy_settings_never_fall_back_to_unrestricted_defaults() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let default = home.join(".config/hunin/config.json");
    fs::create_dir_all(default.parent().unwrap()).unwrap();
    let missing = home.join("missing.json");
    for output in [
        isolated(home).arg(&missing).output().unwrap(),
        isolated(home)
            .env("HUNIN_CONFIG", &missing)
            .output()
            .unwrap(),
    ] {
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
    for body in [
        "{",
        "[]",
        r#"{"data_root":"."}"#,
        r#"{"grants":["hunin_open"]}"#,
        r#"{"targets":[]}"#,
    ] {
        fs::write(&default, body).unwrap();
        let out = isolated(home).output().unwrap();
        assert!(!out.status.success(), "{body}");
        assert!(out.stdout.is_empty());
        if body.contains("grants") || body.contains("targets") {
            assert!(String::from_utf8_lossy(&out.stderr).contains("review"));
        }
    }
    assert!(!home.join(".hunin").exists());
}
