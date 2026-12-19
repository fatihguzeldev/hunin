use super::Result;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    sync::mpsc::{self, TrySendError},
    thread,
    time::Instant,
};

use hunin_app::sidecar::Server;
const INSTRUCTIONS: &str = "hunin is your project's performance engineering workspace. \
         use prior evidence to inform designs, edits and reviews. \
         choose built-in or custom measurements for unresolved questions. \
         keep decisions with their evidence so another agent can continue.";

const VERSION: &str = "2025-11-25";
const MODERN: &str = "2026-07-28";
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const MAX_LINE: u64 = hunin_core::knowledge::MAX_ENVELOPE_BYTES as u64;

#[derive(PartialEq)]
enum Phase {
    New,
    Initializing,
    Ready,
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

struct Call {
    id: Value,
    name: String,
    arguments: Value,
    modern: bool,
    received: Instant,
}

impl Call {
    fn run(self, server: &Server) -> io::Result<()> {
        let result = super::call_at(server, &self.name, self.arguments, self.received);
        write(&success(&self.id, self.modern, result))
    }
}

fn respond(
    phase: &mut Phase,
    mut msg: Value,
    received: Instant,
    dispatch: impl FnOnce(Call) -> Option<Value>,
) -> Option<Value> {
    let arguments = msg
        .get_mut("params")
        .and_then(|params| params.get_mut("arguments"))
        .map(Value::take);
    let id = &msg["id"];
    let Some(method) = msg["method"].as_str().filter(|_| msg["jsonrpc"] == "2.0") else {
        return Some(error(&Value::Null, -32600, "invalid request"));
    };
    if msg.get("id").is_none() {
        if method == "notifications/initialized" && *phase == Phase::Initializing {
            *phase = Phase::Ready;
        }
        return None;
    }
    if !(id.is_string() || id.is_i64() || id.is_u64()) {
        return Some(error(&Value::Null, -32600, "invalid request id"));
    }
    let params = &msg["params"];
    if msg.get("params").is_some() && !params.is_object() {
        return Some(error(id, -32602, "expected object parameters"));
    }
    let meta = &params["_meta"];
    let modern = meta.get(VERSION_KEY).is_some();
    let requested = if modern {
        &meta[VERSION_KEY]
    } else {
        &params["protocolVersion"]
    };
    if modern || method == "initialize" {
        if !requested.is_string() {
            return Some(error(id, -32602, "missing protocol version"));
        }
        if requested != if modern { MODERN } else { VERSION } {
            let mut e = error(id, -32022, "Unsupported protocol version");
            e["error"]["data"] = json!({"supported":[MODERN,VERSION],"requested":requested});
            return Some(e);
        }
    }
    if modern
        && (method == "initialize"
            || !meta["io.modelcontextprotocol/clientCapabilities"].is_object())
    {
        return Some(error(id, -32602, "invalid per-request metadata"));
    }
    let mut result = match method {
        "server/discover" if modern => {
            json!({"supportedVersions":[MODERN,VERSION],"capabilities":{"tools":{}}})
        }
        "ping" => json!({}),
        "initialize" if *phase == Phase::New => {
            if !params["protocolVersion"].is_string()
                || !params["capabilities"].is_object()
                || !params["clientInfo"]["name"].is_string()
                || !params["clientInfo"]["version"].is_string()
            {
                return Some(error(
                    id,
                    -32602,
                    "expected protocolVersion, clientInfo and capabilities",
                ));
            }
            *phase = Phase::Initializing;
            json!({"protocolVersion":VERSION,"capabilities":{"tools":{}},
                "serverInfo":{"name":"hunin","version":env!("CARGO_PKG_VERSION")}})
        }
        _ if !modern && *phase != Phase::Ready => {
            return Some(error(id, -32600, "complete initialization first"));
        }
        "tools/list" => json!({"tools":super::list()}),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Some(error(id, -32602, "missing tool name"));
            };
            if !hunin_app::sidecar::names().any(|tool| tool == name) {
                return Some(error(id, -32602, "unknown tool"));
            }
            return dispatch(Call {
                id: id.clone(),
                name: name.to_owned(),
                arguments: arguments.unwrap_or_else(|| json!({})),
                modern,
                received,
            });
        }
        _ => return Some(error(id, -32601, "method not found")),
    };
    if matches!(method, "initialize" | "server/discover") {
        result["instructions"] = json!(INSTRUCTIONS);
    }
    Some(success(id, modern, result))
}

fn success(id: &Value, modern: bool, mut result: Value) -> Value {
    if modern {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({"io.modelcontextprotocol/serverInfo":{"name":"hunin","version":env!("CARGO_PKG_VERSION")}});
    }
    let mut reply = json!({"jsonrpc":"2.0","id":id});
    reply["result"] = result;
    reply
}

// keep the lock for exactly one complete frame, including its newline.
fn write(response: &Value) -> io::Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, response)?;
    writeln!(output)?;
    output.flush()
}

fn finish(worker: thread::ScopedJoinHandle<io::Result<()>>) -> Result<()> {
    worker.join().map_err(|_| "request worker interrupted")??;
    Ok(())
}

pub fn serve(server: Server) -> Result<()> {
    thread::scope(|scope| {
        // preserve submission order for ordinary writes. waiting for a status must
        // never consume either of the reserved live control slots.
        let (tx, rx) = mpsc::sync_channel::<Call>(4);
        let server = &server;
        let ordinary = scope.spawn(move || rx.into_iter().try_for_each(|call| call.run(server)));
        let mut controls: Vec<thread::ScopedJoinHandle<io::Result<()>>> = Vec::new();
        let mut write_failure: Option<Box<dyn std::error::Error>> = None;
        let mut dispatch = |call: Call| {
            let call = if call.name == "hunin_control"
                && hunin_app::sidecar::is_live_control(&call.arguments)
            {
                for done in controls.extract_if(.., |handle| handle.is_finished()) {
                    if let Err(e) = finish(done) {
                        write_failure.get_or_insert(e);
                    }
                }
                if controls.len() < 2 {
                    controls.push(scope.spawn(move || call.run(server)));
                    return None;
                }
                call
            } else {
                match tx.try_send(call) {
                    Ok(()) => return None,
                    Err(TrySendError::Full(call) | TrySendError::Disconnected(call)) => call,
                }
            };
            let busy = hunin_app::sidecar::tool_error("busy", "too many concurrent requests");
            Some(success(&call.id, call.modern, super::reply::render(busy)))
        };
        let result = read(&mut dispatch);
        drop(tx);
        finish(ordinary)?;
        for handle in controls {
            finish(handle)?;
        }
        write_failure.map_or(result, Err)
    })
}

fn read(dispatch: &mut impl FnMut(Call) -> Option<Value>) -> Result<()> {
    let mut phase = Phase::New;
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        let size = input
            .by_ref()
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut line)?;
        if size == 0 {
            break;
        }
        let received = Instant::now();
        let response = if size as u64 > MAX_LINE {
            if !line.ends_with(b"\n") {
                input.skip_until(b'\n')?;
            }
            Some(error(&Value::Null, -32600, "request exceeds 6 MiB"))
        } else {
            match hunin_core::knowledge::parse_envelope(&line) {
                Ok(msg) => respond(&mut phase, msg, received, &mut *dispatch),
                Err(_) => Some(error(&Value::Null, -32700, "parse error")),
            }
        };
        if let Some(response) = response {
            write(&response)?;
        }
    }
    Ok(())
}
