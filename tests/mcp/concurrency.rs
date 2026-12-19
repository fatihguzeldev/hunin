use super::{node_settings, producer, server, stdio};
use hunin_core::project::Project;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    process::Stdio,
    time::{Duration, Instant},
};

fn tool(id: u32, name: &str, args: &Value) -> Value {
    stdio::request(id, "tools/call", json!({"name":name,"arguments":args}))
}

fn decode(reply: &Value) -> Value {
    serde_json::from_str(
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{reply}")),
    )
    .unwrap()
}

#[test]
fn a_full_queue_of_status_waits_cannot_starve_cancellation_on_the_same_pipe() {
    let dir = tempfile::tempdir().unwrap();
    let path = node_settings(&dir);
    let binding = Project::discover_binding(dir.path(), "example").unwrap();
    let launch = Project::new_id().unwrap();
    let target = hunin_app::borrowed::inspect_process(std::process::id()).unwrap();
    // this submitting client disconnects. the next one can still control the owner.
    let mut status = producer::invoke(
        &path,
        "hunin_measure",
        json!({
            "project":binding,"request_id":launch,"intent":{
                "kind":"observe", "target":target,
                "observations":[{"key":"rss","need":"snapshot","requirements":{"unit":"bytes"}}],
                "schedule":{"count":2,"interval_ms":5000}
            }
        }),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let lookup = json!({"project":binding,"lookup":{"request_id":launch}});
    while status["phase"] != "observing" {
        assert!(
            Instant::now() < deadline
                && matches!(status["status"].as_str(), Some("accepted" | "pending")),
            "{status}"
        );
        std::thread::sleep(Duration::from_millis(20));
        status = producer::invoke(&path, "hunin_open", lookup.clone());
    }
    let mut cancel = status["data"]["controls"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["arguments"]["action"] == "cancel")
        .unwrap()["arguments"]
        .clone();
    let key = Project::new_id().unwrap();
    cancel["request_id"] = json!(key);
    let mut child = server(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(|line| {
            let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
            (msg["id"].as_u64().unwrap(), msg)
        });
    for msg in stdio::init() {
        writeln!(input, "{msg}").unwrap();
    }
    assert_eq!(lines.next().unwrap().0, 1);
    let mut wait = lookup.clone();
    wait["wait_ms"] = json!(2000);
    for id in 2..10 {
        writeln!(input, "{}", tool(id, "hunin_open", &wait)).unwrap();
    }
    // overload confirms the preceding waits were admitted before cancellation.
    let (first, msg) = lines.next().unwrap();
    let rejected = decode(&msg);
    assert_eq!(rejected["error"]["code"], "busy", "{rejected}");
    assert_eq!(rejected["error"]["commit"], "none");
    writeln!(input, "{}", tool(10, "hunin_control", &cancel)).unwrap();
    drop(input);
    let mut responses = BTreeMap::from([(first, rejected)]);
    for (id, msg) in lines {
        assert!(
            responses.insert(id, decode(&msg)).is_none(),
            "duplicate {id}"
        );
    }
    assert!(child.wait().unwrap().success());
    assert_eq!(
        responses.keys().copied().collect::<Vec<_>>(),
        (2..=10).collect::<Vec<_>>()
    );
    let ack = &responses[&10];
    assert_eq!(ack["receipt"]["request_id"], key, "{ack}");
    assert_eq!(ack["data"]["cancelled"], true, "{ack}");
    let mut completed = 0;
    for (_, reply) in responses.range(2..10) {
        if reply["error"]["code"] != "busy" {
            assert_eq!(reply["receipt"]["request_id"], launch, "{reply}");
            assert_eq!(reply["data"]["cancelled"], true, "{reply}");
            completed += 1;
        }
    }
    assert!((1..=5).contains(&completed));
    assert_eq!(producer::invoke(&path, "hunin_control", cancel), *ack);
    assert!(target.same_instance(&hunin_app::borrowed::inspect_process(target.pid).unwrap()));
}

#[test]
fn pipelined_writes_and_lookups_keep_submission_order() {
    let dir = tempfile::tempdir().unwrap();
    let command = server(&dir);
    let binding = Project::discover_binding(dir.path(), "example").unwrap();
    let key = Project::new_id().unwrap();
    let mut inputs = stdio::init();
    inputs.push(tool(
        2,
        "hunin_control",
        &json!({"project":binding,"request_id":key,"action":"create_run"}),
    ));
    inputs.push(tool(
        3,
        "hunin_open",
        &json!({"project":binding,"lookup":{"request_id":key}}),
    ));
    let responses = stdio::exchange(command, inputs);
    let created = decode(&responses[1]);
    assert!(created["receipt"]["run"].is_string(), "{created}");
    assert_eq!(created, decode(&responses[2]));
}
