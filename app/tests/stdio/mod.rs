//! A fresh host per exchange makes replay tests independent of process-local state.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

pub fn cli() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hunin"));
    cmd.arg("mcp");
    cmd
}

pub fn exchange(mut cmd: Command, inputs: Vec<Value>) -> Vec<Value> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for msg in inputs {
        writeln!(stdin, "{msg}").unwrap();
    }
    drop(stdin);
    let replies = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect();
    assert!(child.wait().unwrap().success());
    replies
}

pub fn request(id: u32, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

pub fn init() -> Vec<Value> {
    vec![
        request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"}
            }),
        ),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    ]
}

pub fn call(cmd: Command, name: &str, args: &Value) -> Value {
    let mut messages = init();
    messages.push(request(
        2,
        "tools/call",
        json!({"name":name,"arguments":args}),
    ));
    let mut replies = exchange(cmd, messages);
    assert_eq!(replies.len(), 2, "{name}: {replies:?}");
    assert_eq!(replies[0]["id"], 1, "{name}: {replies:?}");
    assert!(replies[0]["result"].is_object(), "{name}: {replies:?}");
    let response = &mut replies[1];
    assert_eq!(response["id"], 2, "{name}: {response}");
    assert!(response["result"].is_object(), "{name}: {response}");
    response["result"].take()
}
