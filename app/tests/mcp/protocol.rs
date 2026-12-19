use super::stdio::{exchange, init, request};
use super::*;

#[test]
fn both_sidecar_entry_points_offer_the_same_guidance_without_a_project() {
    let dir = tempfile::tempdir().unwrap();
    let mut guidance = None;
    for mut cmd in [stdio::cli(), Command::new(env!("CARGO_BIN_EXE_hunin-mcp"))] {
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
        assert_eq!(
            replies[2]["result"]["tools"],
            json!(hunin_app::sidecar::list())
        );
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
    assert!(r[1]["result"].get("instructions").is_none());
    assert_eq!(r[2]["result"]["tools"].as_array().unwrap().len(), 5);
    assert_eq!(r[3]["error"]["code"], -32601);
    assert_eq!(r[4]["result"], json!({}));
    for (name, args) in [
        ("capture", json!({"input":"x","executable":"/tmp/wrong"})),
        ("capture", json!({"input":" "})),
        ("hotspots", json!({"run":"absent","limit":0})),
        ("evidence", json!({"run":"absent","sample":"node:1"})),
        ("compare_runs", json!({"baseline":[],"changed":[]})),
    ] {
        assert_eq!(call(&dir, name, args)["isError"], true);
    }
}

#[test]
fn oversized_tool_error_is_bounded_and_the_connection_survives() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("workload.cjs"), "").unwrap();
    let mut requests = init();
    requests.push(request(
        2,
        "tools/call",
        json!({"name":"capture","arguments":{"input":"x",("x".repeat(300_000)):true}}),
    ));
    requests.push(request(3, "ping", json!({})));
    let replies = exchange(server(&dir), requests);
    assert_eq!(replies[1]["result"]["isError"], true);
    assert!(replies[1]["result"]["structuredContent"].to_string().len() <= 256 * 1024);
    assert_eq!(replies[2]["result"], json!({}));
}

#[test]
fn non_node_protocol_only_offers_runtime_tools() {
    for flag in ["--cpython", "--go", "--java"] {
        let dir = tempfile::tempdir().unwrap();
        let workload = dir.path().join("workload.py");
        std::fs::write(&workload, "").unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hunin-mcp"));
        cmd.arg(flag)
            .arg(dir.path())
            .arg(std::env::current_exe().unwrap())
            .arg(workload);
        let mut inputs = init();
        inputs.push(request(2, "tools/list", json!({})));
        inputs.push(request(
            3,
            "tools/call",
            json!({"name":"requests","arguments":{"run":"absent"}}),
        ));
        inputs.push(request(
            4,
            "tools/call",
            json!({"name":"capture","arguments":{"input":"a","http":false}}),
        ));
        let r = exchange(cmd, inputs);
        let tools = r[1]["result"]["tools"].as_array().unwrap();
        let expected: &[&str] = if flag == "--cpython" {
            &["capture", "functions", "callers", "compare_runs"]
        } else {
            &["capture", "functions", "compare_runs"]
        };
        assert_eq!(
            tools
                .iter()
                .map(|t| t["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(r[3]["result"]["isError"], true);
        assert!(
            r[3]["result"]["structuredContent"]["error"]
                .as_str()
                .unwrap()
                .contains("http")
        );
        assert!(tools[0]["inputSchema"]["properties"].get("http").is_none());
        assert_eq!(r[2]["error"]["code"], -32602);
    }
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
