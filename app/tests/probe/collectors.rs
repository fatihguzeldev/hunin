use super::*;

#[test]
fn collector_selection_is_bounded_by_the_configured_runtime_before_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let path = dir.path().join("unavailable");
    fs::write(&config,json!({"data_root":dir.path(),"project":"options","probe":{"runtime":"ruby","executable":path,"workload":path}}).to_string()).unwrap();
    let prepared = call(&config, "prepare", json!({}))["structuredContent"].clone();
    assert_eq!(prepared["default_collector"], "metrics");
    let modes: Vec<_> = prepared["collectors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["collector"])
        .collect();
    assert_eq!(json!(modes), json!(["metrics", "wall", "events"]));
    for (collector, function) in [
        ("calls", None),
        ("metrics", Some("run")),
        ("events", Some(" ")),
        ("monitor", Some("run")),
        ("bad", None),
    ] {
        let args = json!({"project":prepared["project"],"request_id":prepared["request_id"],"input":"x","collector":collector,"function":function});
        assert_eq!(call(&config, "measure", args)["isError"], true);
    }
    assert_eq!(
        call(&config, "runs", json!({}))["structuredContent"]["items"],
        json!([])
    );
}

const PYTHON_WORK: &str = r#"import time

def fold():
    time.sleep(0.15)

def run(h):
    fold()
    h.measure('rows', 1, 'rows')
    return 42
"#;

#[test]
#[ignore = "requires HUNIN_PYTHON"]
fn python_collector_selection_and_replay() {
    collector_replay(
        "python",
        "HUNIN_PYTHON",
        "work.py",
        PYTHON_WORK,
        ["wall", "calls"],
    );
}

#[test]
#[ignore = "requires HUNIN_PYPY"]
fn pypy_collector_selection_and_replay() {
    collector_replay(
        "pypy",
        "HUNIN_PYPY",
        "work.py",
        PYTHON_WORK,
        ["wall", "calls"],
    );
}

#[test]
#[ignore = "requires HUNIN_RUBY"]
fn ruby_collector_selection_and_replay() {
    let ruby = r#"def fold
  sleep 0.15
end

def run(h)
  fold
  h.measure('rows', 1, 'rows')
  42
end
"#;
    collector_replay("ruby", "HUNIN_RUBY", "work.rb", ruby, ["wall", "events"]);
}

#[test]
#[ignore = "requires HUNIN_PHP and HUNIN_XDEBUG"]
fn php_collector_selection_and_replay() {
    let php = r#"<?php
function fold() { return 42; }

function run($h) {
    $h->measure('rows', 1, 'rows');
    return fold();
}
"#;
    collector_replay("php", "HUNIN_PHP", "work.php", php, ["monitor", "costs"]);
}

fn collector_replay(runtime: &str, exe: &str, file: &str, code: &str, modes: [&str; 2]) {
    let dir = tempfile::tempdir().unwrap();
    let workload = dir.path().join(file);
    let config = dir.path().join("config.json");
    let mut plan =
        json!({"runtime":runtime,"executable":std::env::var(exe).unwrap(),"workload":workload});
    if runtime == "php" {
        plan["xdebug_extension"] = json!(std::env::var("HUNIN_XDEBUG").unwrap());
    }
    fs::write(
        &config,
        json!({"data_root":dir.path(),"project":"options","probe":plan}).to_string(),
    )
    .unwrap();
    for mode in modes {
        fs::write(&workload, code).unwrap();
        let key = call(&config, "prepare", json!({}))["structuredContent"].clone();
        let retry = json!({"project":key["project"],"request_id":key["request_id"]});
        let mut args = retry.clone();
        args["input"] = json!("one");
        args["function"] = json!("fold");
        args["collector"] = json!(mode);
        let result = call(&config, "measure", args.clone());
        assert_eq!(result["isError"], false, "{runtime} {mode}: {result}");
        let body = &result["structuredContent"];
        assert_eq!(body["collector"], mode);
        assert_eq!(body["report"]["output"], 42);
        assert_eq!(body["events"][0]["measurement"]["value"], 1);
        let evidence = &body["evidence_quality"];
        assert_eq!(
            evidence["status"], "target_observed",
            "{runtime} {mode}: {body}"
        );
        assert!(evidence["matches"].as_u64().unwrap() > 0);
        // recovery must succeed even after the original workload disappears.
        fs::remove_file(&workload).unwrap();
        assert_eq!(call(&config, "request", retry), result);
        assert_eq!(call(&config, "measure", args.clone()), result);
        args["function"] = json!("changed");
        assert_eq!(call(&config, "measure", args)["isError"], true);
        let records = call(
            &config,
            "records",
            json!({"run":body["run"],"source":body["source"],"schema":evidence["schema"]}),
        );
        assert!(
            !records["structuredContent"]["records"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        call(&config, "runs", json!({}))["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
