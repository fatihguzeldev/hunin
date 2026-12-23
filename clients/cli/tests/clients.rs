use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

fn command(project: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hunin"));
    cmd.arg("--project").arg(project);
    cmd
}

fn cli(project: &Path, operation: &str, input: Value) -> Value {
    let mut child = command(project)
        .args(["--json", operation, "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write!(child.stdin.take().unwrap(), "{input}").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{operation} {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    if let Some(request) = input["request"].as_str() {
        assert!(String::from_utf8_lossy(&output.stderr).contains(request));
    }
    serde_json::from_slice(&output.stdout).unwrap()
}

fn session(child: &mut std::process::Child) -> impl FnMut(u64, &str, Value) -> Value {
    let mut sender = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    move |id, method: &str, params: Value| {
        writeln!(
            sender,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        let reply: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(reply["id"], id);
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].clone()
    }
}

#[test]
fn invalid_cli_input_does_not_create_a_project() {
    let dir = tempfile::tempdir().unwrap();
    let result = command(dir.path())
        .args(["--json", "init", "[]"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(result.stdout.is_empty());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn cli_history_survives_fresh_stdio_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    cli(project, "init", json!({}));
    let receipt = cli(
        project,
        "contribute",
        json!({
            "request":"contribution","source":"external","rows":[
                {"value":u64::MAX,"note":"data only <script>bad()</script>"},
                {"value":0,"note":"x".repeat(65536)}
            ]
        }),
    );
    let args = json!({"id":receipt["id"],"query":{"op":"rows"},"limit":1});
    let first = cli(project, "query", args.clone());
    assert_eq!(first["rows"][0]["value"], u64::MAX);
    let mut child = command(project)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut rpc = session(&mut child);
    let init = rpc(
        1,
        "initialize",
        json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
    );
    assert_eq!(init["protocolVersion"], "2025-06-18");
    let catalog = rpc(2, "tools/list", json!({}));
    let tools = catalog["tools"].as_array().unwrap();
    assert!(
        tools
            .iter()
            .any(|t| t["name"] == "record" && t["annotations"]["readOnlyHint"] == false)
    );
    let call = |name: &str, arguments: Value| json!({"name":name,"arguments":arguments});
    let result = rpc(3, "tools/call", call("query", args.clone()));
    assert_eq!(result["structuredContent"], first);
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("18446744073709551615")
    );
    let bad = rpc(4, "tools/call", call("save", args.clone()));
    assert_eq!(bad["isError"], true);
    let mut args = args;
    args["cursor"] = first["cursor"].clone();
    let truncated = rpc(5, "tools/call", call("query", args.clone()));
    let mut next = truncated["structuredContent"]["next"]["arguments"].clone();
    next["arguments"] = args;
    next["limit"] = json!(16);
    let fragment = rpc(6, "tools/call", call("read_response", next.clone()));
    assert_eq!(fragment["structuredContent"]["next_offset"], 16);
    next["operation"] = json!("init");
    let forbidden = rpc(7, "tools/call", call("read_response", next));
    assert_eq!(forbidden["isError"], true);
    drop(rpc);
    assert!(child.wait().unwrap().success());
    assert_eq!(
        cli(project, "status", json!({}))["revision"],
        first["revision"]
    );
}

#[test]
fn cancelling_a_wait_does_not_stop_attached_work() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    cli(project, "init", json!({}));
    // An idle stdio server stays alive until we close our private pipe.
    let mut target = command(project)
        .arg("mcp")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let input = json!({
        "plan":{"mode":"attach","pid":target.id(),"sources":["process"],"duration_ms":4000},
        "request":"observe"
    });
    let submission = command(project)
        .args(["record", "--json", "--wait-ms", "0", &input.to_string()])
        .output()
        .unwrap();
    assert_eq!(
        submission.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&submission.stderr)
    );
    let recording: Value = serde_json::from_slice(&submission.stdout).unwrap();
    assert_eq!(recording["timed_out"], true);
    let id = &recording["id"];
    // Wait for a real sample before asking to stop an attached session.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while cli(project, "query", json!({"id":id,"limit":1}))["rows"]
        .as_array()
        .unwrap()
        .is_empty()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "attachment did not publish"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut session = command(project)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = session.stdin.take().unwrap();
    let mut lines = BufReader::new(session.stdout.take().unwrap()).lines();
    for request in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"wait","arguments":{"id":id,"timeout_ms":3000}}}),
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"control","arguments":{"id":id,"request":"stop","action":"stop"}}}),
    ] {
        writeln!(stdin, "{request}").unwrap();
    }
    drop(stdin);
    let first: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    let next: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(first["id"], 1);
    assert_eq!(next["id"], 3);
    assert_eq!(next["result"]["isError"], false, "{next}");
    assert!(session.wait().unwrap().success());
    assert!(lines.next().is_none());
    assert!(target.try_wait().unwrap().is_none());
    let ended = cli(project, "wait", json!({"id":id,"timeout_ms":2000}));
    assert_eq!(ended["status"], "stopped", "{ended}");
    assert!(target.try_wait().unwrap().is_none());
    drop(target.stdin.take());
    assert!(target.wait().unwrap().success());
}

#[test]
fn delegated_tools_and_continuations_track_access_changes() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    cli(project, "init", json!({}));
    let receipt = cli(
        project,
        "contribute",
        json!({
            "request":"large","source":"queue","rows":[{"value":u64::MAX,"note":"x".repeat(75_000)}]
        }),
    );
    let policy = dir.path().join("access.json");
    let publish = |fields: Value| {
        let id = receipt["id"].as_str().unwrap();
        std::fs::write(
            &policy,
            json!({"project":receipt["project"],"items":{(id):{"sources":{"queue":fields}}}})
                .to_string(),
        )
        .unwrap();
    };
    publish(json!(["value", "note"]));
    let catalog = command(project)
        .env("HUNIN_SCOPE_FILE", &policy)
        .args(["help", "--json"])
        .output()
        .unwrap();
    let tools: Value = serde_json::from_slice(&catalog.stdout).unwrap();
    assert!(
        tools
            .as_array()
            .unwrap()
            .iter()
            .all(|op| op["effect"] == "read" && op["name"] != "original")
    );
    let names = command(project)
        .env("HUNIN_SCOPE_FILE", &policy)
        .args(["completion", "re"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(names.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["read", "related", "reevaluate", "relevance"]
    );
    let mut child = command(project)
        .env("HUNIN_SCOPE_FILE", &policy)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut rpc = session(&mut child);
    rpc(1, "initialize", json!({}));
    let available = rpc(2, "tools/list", json!({}));
    let names: Vec<_> = available["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"query"));
    assert!(
        !names
            .iter()
            .any(|name| matches!(*name, "original" | "export" | "record" | "control" | "sdk"))
    );
    let first = rpc(
        3,
        "tools/call",
        json!({"name":"query","arguments":{"id":receipt["id"]}}),
    );
    let next = &first["structuredContent"]["next"]["arguments"];
    assert_eq!(next["arguments"]["revision"], receipt["revision"]);
    assert_eq!(next["arguments"]["project"], receipt["project"]);
    publish(json!(["value"]));
    let retry = rpc(
        4,
        "tools/call",
        json!({"name":"read_response","arguments":next}),
    );
    assert_eq!(retry["isError"], true);
    assert!(!retry.to_string().contains("xxxxxxxx"));
    let narrowed = rpc(
        5,
        "tools/call",
        json!({"name":"query","arguments":{"id":receipt["id"]}}),
    );
    let row = &narrowed["structuredContent"]["rows"][0];
    assert_eq!(row["value"], u64::MAX);
    assert!(row.get("note").is_none());
    let forbidden = rpc(
        6,
        "tools/call",
        json!({"name":"reevaluate","arguments":{"id":receipt["id"]}}),
    );
    assert_eq!(forbidden["isError"], true);
    assert!(!forbidden.to_string().contains("xxxxxxxx"));
    drop(rpc);
    assert!(child.wait().unwrap().success());
}

#[test]
fn transferred_eventpipe_task_evidence_has_the_same_scope_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let target = dir.path().join("target");
    let file = dir.path().join("trace.json");
    let bundle = dir.path().join("portable.hunin");
    let events = [
        (7, "TaskScheduled/Send", 21),
        (8, "TaskExecute/Start", 22),
        (0, "Thread/Sample", 22),
        (9, "TaskExecute/Stop", 22),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (ty, name, thread))| {
        let mut event = json!({"id":11+i,"event_id":ty,"name":name,
                "process":77,"process_index":3,"thread":thread,"thread_index":thread-20,
                "time_qpc":100*i,"time_ns":100*i,"uncertainty_ns":1,
                "provider":"System.Threading.Tasks.TplEventSource",
                "provider_guid":"2e5dba47-a3d2-4d16-8ee0-6671ffdcd7b5",
                "payload":{"TaskID":9,"OriginatingTaskID":2}});
        if ty == 0 {
            event["provider"] = json!("Microsoft-DotNETCore-SampleProfiler");
            event["provider_guid"] = json!("3c530d44-97ae-513a-1e6d-783e8f8e03a9");
            event["payload"] = json!({"Type":"Waiting"});
        }
        event
    })
    .collect::<Vec<_>>();
    std::fs::write(
        &file,
        json!({"format":"hunin-eventpipe-v1","traceevent":"4.0.0","frequency":1000000000,
        "origin_qpc":0,"events_lost":0,"frames":[],"stacks":[],"events":events})
        .to_string(),
    )
    .unwrap();
    cli(&source, "init", json!({}));
    let kept = cli(
        &source,
        "import",
        json!({"request":"keep","path":file,"format":"eventpipe-json"}),
    );
    std::fs::remove_file(file).unwrap();
    cli(
        &source,
        "export",
        json!({"request":"pack","id":kept["id"],"path":bundle}),
    );
    cli(&target, "init", json!({}));
    let copy = cli(
        &target,
        "restore",
        json!({"request":"restore","path":bundle}),
    );
    std::fs::remove_file(bundle).unwrap();
    let args = json!({"id":copy["id"],"query":{"op":"relations","to":{"task":9}}});
    let expected = cli(&target, "query", args.clone());
    let edges = expected["rows"].as_array().unwrap();
    assert!(
        edges
            .iter()
            .all(|r| r["scope"]["context"] == "etlx-process:3" && r["scope"]["pid"] == 77)
    );
    assert!(
        edges
            .iter()
            .any(|r| r["link"]["authority"] == "observed" && r["link"]["from"]["task"] == 2)
    );
    assert!(edges.iter().any(|r| r["link"]["authority"] == "derived"
        && r["link"]["from"]["worker"] == 22
        && r["link"]["start_event"] == 12
        && r["link"]["stop_event"] == 14));
    let mut child = command(&target)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut rpc = session(&mut child);
    rpc(1, "initialize", json!({}));
    let result = rpc(2, "tools/call", json!({"name":"query","arguments":args}));
    drop(rpc);
    assert!(child.wait().unwrap().success());
    assert_eq!(result["structuredContent"], expected);
    assert_eq!(
        serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(),
        expected
    );
}

#[test]
fn delegated_fields_keep_unit_conflicts_and_do_not_upgrade_observations_to_totals() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let project = project.as_path();
    cli(project, "init", json!({}));
    let record = |source: &str, rows: Value| {
        cli(
            project,
            "contribute",
            json!({"request":source,"source":source,"rows":rows}),
        )
    };
    let timer_rows=json!([0,7,7,null,{}]).as_array().unwrap().iter().map(|delay|{
        let mut row=json!({"fields":{"queue.delay":{"unit":"ns","meaning":"private definition","additive":false},"hidden":{"unit":"secret"}}});
        if !delay.is_object(){row["queue"]=json!({"delay":delay});}
        row
    }).collect::<Vec<Value>>();
    let timer = record("timer", Value::Array(timer_rows));
    let cycles = record(
        "cycles",
        json!([{"queue":{"delay":7},"units":{"queue":{"delay":"cycles"}}}]),
    );
    let counters = record(
        "counter",
        json!([
            {"quantity":"cumulative","unit":"ns","value":10},{"quantity":"cumulative","unit":"ns","value":20}
        ]),
    );
    let loss = record(
        "loss",
        json!([
            {"value":4,"coverage":"partial","units":{"value":{"secret":"private unit"}}}
        ]),
    );
    let whole = record(
        "whole",
        json!([{"value":4,"unit":"ns"},{"value":6,"unit":"ns"}]),
    );
    let policy = dir.path().join("policy.json");
    let grants = |timer_fields: Value| {
        std::fs::write(
            &policy,
            json!({"project":timer["project"],"items":{
                (timer["id"].as_str().unwrap()):{"sources":{"timer":timer_fields}},
                (cycles["id"].as_str().unwrap()):{"sources":{"cycles":["queue"]}},
                (counters["id"].as_str().unwrap()):{"sources":{"counter":["value"]}},
                (loss["id"].as_str().unwrap()):{"sources":{"loss":["value"]}},
                (whole["id"].as_str().unwrap()):{"sources":{"whole":true}}
            }})
            .to_string(),
        )
        .unwrap()
    };
    grants(json!(["queue.delay"]));
    let mut child = command(project)
        .env("HUNIN_SCOPE_FILE", &policy)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut rpc = session(&mut child);
    rpc(1, "initialize", json!({}));
    let mut id = 1;
    let mut compare = |args: Value, available: bool| -> Value {
        let out = command(project)
            .env("HUNIN_SCOPE_FILE", &policy)
            .args(["--json", "query", &args.to_string()])
            .output()
            .unwrap();
        id += 1;
        let response = rpc(id, "tools/call", json!({"name":"query","arguments":args}));
        assert_eq!(out.status.success(), available, "{args} {response}");
        assert_eq!(response["isError"], !available, "{args} {response}");
        for hidden in ["private definition", "private unit", "secret"] {
            assert!(!response.to_string().contains(hidden), "{response}");
            assert!(!String::from_utf8_lossy(&out.stderr).contains(hidden));
        }
        if !available {
            return Value::Null;
        }
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(answer, response["structuredContent"]);
        assert_eq!(answer["provisional"], true);
        answer
    };
    let fields = compare(json!({"id":timer["id"],"query":{"op":"fields"}}), true);
    let delay = fields["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "queue.delay")
        .unwrap();
    assert_eq!(delay["unit"], "ns");
    assert_eq!(delay["present"], 4);
    assert_eq!(delay["null"], 1);
    assert_eq!(delay["absent"], 1);
    let rows = compare(json!({"id":timer["id"]}), true);
    assert_eq!(rows["rows"][0]["fields"]["queue.delay"]["additive"], false);
    let group = json!({"op":"count","group_by":"queue.delay","where":{"queue.delay":{"min":7,"unit":"ns"}}});
    assert_eq!(
        compare(json!({"id":timer["id"],"query":group}), true)["rows"][0]["count"],
        2
    );
    for (predicate, count) in [
        (json!(0), 1),
        (json!(null), 1),
        (json!({"present":false}), 1),
        (json!({"present":true}), 4),
    ] {
        assert_eq!(
            compare(
                json!({"id":timer["id"],"query":{"op":"count","where":{"queue.delay":predicate}}}),
                true
            )["rows"][0]["count"],
            count
        );
    }
    let together = json!({"id":timer["id"],"also":[cycles["id"]],"query":{"op":"count","group_by":"queue.delay"}});
    compare(together.clone(), false);
    let by_source = compare(
        json!({"id":timer["id"],"also":[cycles["id"]],"query":{"op":"count","group_by":["_source","queue.delay"]}}),
        true,
    );
    assert_eq!(by_source["rows"].as_array().unwrap().len(), 5);
    compare(
        json!({"id":timer["id"],"query":{"op":"total","field":"queue.delay"}}),
        false,
    );
    let labels = compare(json!({"id":counters["id"]}), true);
    assert_eq!(labels["rows"][0]["units"]["value"], "ns");
    compare(json!({"id":counters["id"],"query":{"op":"total"}}), false);
    compare(json!({"id":loss["id"]}), true);
    compare(
        json!({"id":loss["id"],"query":{"op":"distribution"}}),
        false,
    );
    let total = compare(
        json!({"id":whole["id"],"also":[timer["id"]],"source":"whole","query":{"op":"total"}}),
        true,
    );
    assert_eq!(total["rows"][0]["value"], 10);
    grants(json!([]));
    compare(together, false);
    drop(rpc);
    assert!(child.wait().unwrap().success());
}
