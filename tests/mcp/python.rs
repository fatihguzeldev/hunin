use super::*;

fn python(dir: &TempDir, exe: &std::path::Path, name: &str, args: Value) -> Value {
    query(&settings(dir, "python", exe, "workload.py"), name, args)
}

#[test]
#[ignore = "requires HUNIN_PYTHON with venv"]
fn python_capture_preserves_venv_checks_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    let venv = dir.path().join("venv");
    assert!(
        Command::new(std::env::var_os("HUNIN_PYTHON").unwrap())
            .args(["-m", "venv", "--without-pip"])
            .arg(&venv)
            .status()
            .unwrap()
            .success()
    );
    let exe = venv.join(if cfg!(windows) {
        "Scripts/python.exe"
    } else {
        "bin/python"
    });
    let path = dir.path().join("workload.py");
    std::fs::write(
        &path,
        "import sys\ndef run(): return sys.prefix != sys.base_prefix\n",
    )
    .unwrap();
    let call = |name, args| python(&dir, &exe, name, args);
    for args in [
        json!({"input":"x","http":true}),
        json!({"input":"x","http":false}),
    ] {
        assert_eq!(call("capture", args)["status"], "error");
    }
    let capture = || call("capture", json!({"input":"test","expected":true}));
    let a = capture();
    assert_eq!(a["status"], "complete", "{a}");
    let a = &a["data"]["run"];
    let b = capture();
    assert_eq!(
        call(
            "compare",
            json!({"baseline":[a],"changed":[b["data"]["run"]]})
        )["data"]["result"]["checks_preserved"],
        true
    );
    std::fs::write(path, "def run(): raise ValueError('expected failure')\n").unwrap();
    let failure = capture();
    assert_eq!(failure["data"]["application_success"], false);
    assert!(
        failure["data"]["application_error"]
            .as_str()
            .unwrap()
            .contains("expected failure")
    );
}

#[test]
#[ignore = "requires HUNIN_PYTHON"]
fn python_functions_and_callers_are_retained_aggregates() {
    let dir = tempfile::tempdir().unwrap();
    let exe = std::path::PathBuf::from(std::env::var_os("HUNIN_PYTHON").unwrap());
    let workload = dir.path().join("workload.py");
    std::fs::write(
        &workload,
        r#"def leaf(n):
    if n: return leaf(n-1)
    return sum(i*i for i in range(50000))
def parent(): return leaf(2)
def run():
    parent()
    parent()
    leaf(0)
    return 3
"#,
    )
    .unwrap();
    let call = |name, args| python(&dir, &exe, name, args);
    let cap = call("capture", json!({"input":"calls","expected":3}));
    assert_eq!(cap["status"], "complete", "{cap}");
    let run = &cap["data"]["run"];
    std::fs::write(workload, "raise RuntimeError('must not reload')").unwrap();
    let mut offset = 0;
    let mut rows = Vec::new();
    loop {
        let page = call("functions", json!({"run":run,"limit":30,"offset":offset}));
        assert_eq!(page["status"], "complete", "{page}");
        let body = &page["data"];
        assert_eq!(body["thread_coverage"], "unknown");
        rows.extend_from_slice(body["functions"].as_array().unwrap());
        let Some(next) = body["next_offset"].as_u64() else {
            break;
        };
        assert!(next > offset);
        assert_eq!(next as usize, rows.len());
        offset = next;
    }
    assert!(
        rows.windows(2)
            .all(|pair| pair[0]["self_seconds"].as_f64() >= pair[1]["self_seconds"].as_f64())
    );
    let leaf = rows.iter().find(|r| r["function"] == "leaf").unwrap();
    assert_eq!(leaf["calls"], 7);
    assert_eq!(leaf["recursive_calls"], 4);
    assert!(
        leaf["location"]
            .as_str()
            .unwrap()
            .ends_with("workload.py:1")
    );
    let callers = |offset| {
        call(
            "callers",
            json!({"run":run,"function_id":leaf["id"],"limit":1,"offset":offset}),
        )
    };
    let first = callers(0);
    assert_eq!(first["status"], "complete", "{first}");
    let first = &first["data"];
    assert_eq!(first["callers"][0]["function"], "leaf");
    assert_eq!(first["callers"][0]["calls"], 4);
    assert_eq!(first["next_offset"], 1);
    let next = callers(1);
    assert_eq!(next["data"]["callers"][0]["function"], "parent");
    assert_eq!(next["data"]["callers"][0]["calls"], 2);
    assert_eq!(callers(2)["data"]["next_offset"], Value::Null);
    assert_eq!(callers(4)["status"], "error");
    assert_eq!(
        call("functions", json!({"run":run,"limit":0}))["status"],
        "error"
    );
    assert_eq!(
        call("callers", json!({"run":run,"function_id":999999}))["status"],
        "error"
    );
}
