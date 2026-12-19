use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

#[test]
fn guides_match_scaffolds_and_release_checks_the_reviewed_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let host = tmp.path().join("host.json");
    fs::write(
        &host,
        json!({"data_root":tmp.path().join("store")}).to_string(),
    )
    .unwrap();
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_hunin"))
            .current_dir(tmp.path())
            .arg("--config")
            .arg(&host)
            .arg("--json")
            .args(args)
            .output()
            .unwrap()
    };
    let ok = |args: &[&str]| -> Value {
        let result = invoke(args);
        assert!(result.status.success(), "{args:?}: {result:?}");
        serde_json::from_slice(&result.stdout).unwrap()
    };
    let list = ok(&["sdk", "list"]);
    for lang in list["data"]["languages"].as_array().unwrap() {
        let lang = lang.as_str().unwrap();
        let guide = ok(&["sdk", "guide", lang]);
        let scaffold = ok(&["sdk", lang, lang]);
        assert_eq!(scaffold["data"]["files"], guide["data"]["files"]);
        assert!(
            tmp.path()
                .join(lang)
                .join(guide["data"]["entry"].as_str().unwrap())
                .is_file()
        );
    }
    assert!(!tmp.path().join("store").exists());
    assert!(!invoke(&["sdk", "python", "python"]).status.success());
    ok(&["project", "create", "sample"]);
    let staged = ok(&["sdk", "stage", "typescript", "--runtime", "node"]);
    let data = &staged["data"];
    let workspace = data["workspace"].as_str().unwrap();
    let path = Path::new(data["path"].as_str().unwrap());
    assert!(path.join("probe.mts").is_file());
    assert!(
        !invoke(&["sdk", "release", workspace, "--digest", "invalid"])
            .status
            .success()
    );
    assert!(path.is_dir());
    ok(&[
        "sdk",
        "release",
        workspace,
        "--digest",
        data["digest"].as_str().unwrap(),
    ]);
    assert!(!path.exists());
    assert!(!invoke(&["sdk", "stage", "javascript"]).status.success());
    assert!(!invoke(&["sdk", "stage", "browser"]).status.success());
    let browser = ok(&["sdk", "stage", "javascript", "--browser", "firefox"]);
    assert_eq!(browser["data"]["language"], "browser");
    assert_eq!(browser["data"]["runtime"], "node");
    assert_eq!(browser["data"]["producer"]["entry"], "probe.html");
    let compiled = ok(&["sdk", "stage", "rust"]);
    assert_eq!(compiled["data"]["entry"], "probe.rs");
    assert_eq!(
        compiled["data"]["producer"]["entry"],
        format!("probe{}", std::env::consts::EXE_SUFFIX)
    );
}
