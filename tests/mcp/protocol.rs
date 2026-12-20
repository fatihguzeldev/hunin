use super::stdio::{exchange, init, request};
use super::*;

#[test]
fn both_protocol_modes_offer_the_same_guidance_without_a_project() {
    let dir = tempfile::tempdir().unwrap();
    let mut guidance = None;
    {
        let mut cmd = stdio::cli();
        cmd.env("HOME", dir.path())
            .env("USERPROFILE", dir.path())
            .env_remove("HUNIN_CONFIG");
        let mut requests = vec![request(
            0,
            "server/discover",
            json!({"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientCapabilities":{}}}),
        )];
        requests.extend(init());
        requests.push(request(2, "tools/list", json!({})));
        requests.push(request(3, "tools/call", json!({"name":"not_a_tool"})));
        requests.push(request(4, "tools/call", json!({"name":"hunin_guide"})));
        let replies = exchange(cmd, requests);
        assert_eq!(replies.len(), 5);
        assert_eq!(replies[3]["error"]["code"], -32602);
        let directory: Value =
            serde_json::from_str(replies[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(
            directory["data"]["tools"],
            json!(hunin_app::sidecar::names().collect::<Vec<_>>())
        );
        for reply in &replies[..2] {
            let text = reply["result"]["instructions"].as_str().unwrap();
            assert!(!text.trim().is_empty());
            assert_eq!(guidance.get_or_insert(text.to_owned()), text);
        }
        assert!(replies[2]["result"].get("instructions").is_none());
        assert_eq!(replies[2]["result"]["tools"], json!(hunin_mcp::list()));
    }
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

#[test]
fn protocol_discovery_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("workload.cjs"), "").unwrap();
    let mut requests = vec![request(0, "tools/list", json!({}))];
    requests.extend(init());
    requests.push(request(2, "tools/list", json!({})));
    requests.push(request(3, "unknown", json!({})));
    requests.push(request(4, "ping", json!({})));
    let r = exchange(server(&dir), requests);
    assert_eq!(r.len(), 5);
    assert!(r[0]["error"].is_object());
    assert_eq!(r[1]["result"]["capabilities"]["tools"], json!({}));
    assert!(r[1]["result"]["instructions"].is_string());
    assert_eq!(r[2]["result"]["tools"].as_array().unwrap().len(), 11);
    assert_eq!(r[3]["error"]["code"], -32601);
    assert_eq!(r[4]["result"], json!({}));
    for (name, args) in [
        ("capture", json!({"input":"x","executable":"/tmp/wrong"})),
        ("capture", json!({"input":" "})),
        ("hotspots", json!({"run":"absent","limit":0})),
        ("evidence", json!({"run":"absent","sample":"node:1"})),
        ("compare", json!({"baseline":[],"changed":[]})),
    ] {
        assert_eq!(call(&dir, name, args)["status"], "error");
    }
}

#[test]
fn failed_capture_reopens_without_an_application_report() {
    use hunin_core::{
        control::{Controller, RunIntent},
        project::Project,
    };

    let dir = tempfile::tempdir().unwrap();
    let path = node_settings(&dir);
    let project = Project::open(dir.path(), "example").unwrap();
    let inv = project
        .create_investigation("i", "test", json!({}))
        .unwrap();
    let run = project.create_run(&inv, "r", json!({})).unwrap();
    let controller = Controller::new(project);
    let key = controller
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Launch {
                run: run.clone(),
                arguments: json!({"runtime":"Node"}),
            },
        )
        .unwrap()
        .outcome
        .request;
    let effect = controller.dispatch(&key).unwrap();
    let failure = json!({
        "error":"execution: source readiness deadline exceeded",
        "application_outcome":"unknown", "collection_complete":false, "cleanup_pending":false
    });
    controller
        .complete(&key, effect.generation, false, failure.clone())
        .unwrap();
    drop(controller);

    let reply = producer::open(&path, "measurements", json!({"run":"r"}));
    assert_eq!(reply["status"], "complete", "{reply}");
    assert_eq!(reply["data"]["state"], "failed");
    assert_eq!(reply["data"]["run"], "r");
    assert_eq!(reply["data"]["request_id"], key.id);
    assert_eq!(reply["data"]["failure"], failure);
    assert!(reply["data"].get("output").is_none());
}

#[test]
fn oversized_tool_error_is_bounded_and_the_connection_survives() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("workload.cjs"), "").unwrap();
    let mut requests = init();
    requests.push(request(
        2,
        "tools/call",
        json!({"name":"hunin_find","arguments":{"catalog":"runs",("x".repeat(300_000)):true}}),
    ));
    requests.push(request(3, "ping", json!({})));
    let mut replies = exchange(server(&dir), requests);
    replies.sort_by_key(|r| r["id"].as_u64());
    assert_eq!(replies[1]["result"]["isError"], true);
    assert!(
        replies[1]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .len()
            <= 64 * 1024
    );
    assert_eq!(replies[2]["result"], json!({}));
}

#[test]
fn producer_digest_covers_native_and_sdk_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("host.json");
    let exe = dir.path().join("tool.exe");
    let script = dir.path().join("work.py");
    std::fs::write(&exe, "build a").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(&script, "source a").unwrap();
    for (settings, file) in [
        (
            json!({"runtime":"python","executable":exe,"workload":script}),
            &script,
        ),
        (
            json!({"language":"rust","executable":exe,"directory":dir.path()}),
            &exe,
        ),
    ] {
        producer::fixture(&path, dir.path(), "example", settings);
        let prepared = producer::discover(&path);
        let mut intent =
            json!({"kind":"producer","producer":"fixture","digest":prepared["digest"],"input":"a"});
        if let Some(collector) = prepared.get("default_collector") {
            intent["collector"] = collector.clone();
        }
        let plan = || {
            producer::invoke(
                &path,
                "hunin_plan",
                json!({"project":prepared["project"],"trials":[{"intent":intent}],"verify_inputs":true}),
            )
        };
        assert_eq!(plan()["data"]["effects"]["readiness"], "verified");
        std::fs::write(file, "replacement").unwrap();
        assert_eq!(plan()["status"], "incomplete");
        assert_ne!(prepared["digest"], producer::discover(&path)["digest"]);
    }
    assert_eq!(producer::runs(&path)["data"]["items"], json!([]));
}

#[test]
fn producer_settings_are_checked_again_before_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let path = node_settings(&dir);
    std::fs::write(dir.path().join("workload.cjs"), "").unwrap();
    std::fs::write(dir.path().join("work.py"), "").unwrap();
    std::fs::write(dir.path().join("work"), "").unwrap();
    let names = producer::invoke(&path, "hunin_find", json!({"catalog":"producers"}));
    assert_eq!(names["data"]["producers"], json!(["fixture"]));
    let prepared = producer::discover(&path);
    assert!(prepared["digest"].is_string());
    producer::fixture(
        &path,
        dir.path(),
        "example",
        json!({"capture":"python","executable":std::env::current_exe().unwrap(),"workload":dir.path().join("work.py")}),
    );
    let stale = producer::invoke(
        &path,
        "hunin_measure",
        json!({"project":prepared["project"],"request_id":prepared["request_id"],"intent":{"kind":"producer","producer":"fixture","digest":prepared["digest"],"input":"a"}}),
    );
    assert_eq!(stale["status"], "error", "{stale}");
    assert!(stale.to_string().contains("stale_binding"), "{stale}");
    for runtime in ["python", "java", "go"] {
        producer::fixture(
            &path,
            dir.path(),
            "example",
            json!({"capture":runtime,"executable":std::env::current_exe().unwrap(),"workload":dir.path().join("work")}),
        );
        let invalid = producer::start(&path, json!({"input":"a","http":false}));
        assert_eq!(invalid["status"], "error", "{invalid}");
        assert!(invalid.to_string().contains("http"), "{invalid}");
    }
    assert_eq!(producer::runs(&path)["data"]["items"], json!([]));
}

#[test]
fn per_request_negotiation_does_not_establish_ambient_authority() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("workload.cjs"), "").unwrap();
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{}});
    let r = exchange(
        server(&dir),
        vec![
            request(1, "server/discover", json!({"_meta":meta})),
            request(2, "tools/list", json!({"_meta":meta})),
            request(3, "tools/list", json!({})),
            request(
                4,
                "tools/call",
                json!({"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}),
            ),
            request(
                5,
                "tools/call",
                json!({"_meta":{"io.modelcontextprotocol/protocolVersion":"unsupported"}}),
            ),
        ],
    );
    assert_eq!(r[0]["result"]["supportedVersions"][0], "2026-07-28");
    assert_eq!(r[1]["result"]["resultType"], "complete");
    assert!(r[2]["error"].is_object());
    assert_eq!(r[3]["error"]["code"], -32602);
    assert_eq!(r[4]["error"]["code"], -32022);
}

#[test]
fn obsolete_launches_never_start_a_different_server() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    let file = dir.path().join("probe.json");
    std::fs::write(
        &file,
        json!({"data_root":root,"project":"example","probe":{
            "runtime":"python","executable":std::env::current_exe().unwrap(),"workload":file
        }})
        .to_string(),
    )
    .unwrap();
    for flag in [None, Some("--cpython"), Some("--go"), Some("--java")] {
        let out = stdio::cli()
            .args(flag)
            .arg(&root)
            .arg(std::env::current_exe().unwrap())
            .arg(&file)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
    }
    let out = stdio::cli().arg(&file).output().unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("producers"),
        "{out:?}"
    );
    assert!(!root.exists());
}
