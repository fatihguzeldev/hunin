use super::Result;
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};

pub trait Tools {
    const INSTRUCTIONS: Option<&'static str> = None;

    fn list(&self) -> Vec<Value>;
    fn supports(&self, name: &str) -> bool {
        self.list().iter().any(|tool| tool["name"] == name)
    }
    fn call(&self, name: &str, args: Value) -> Value;
}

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

fn respond<T: Tools>(server: &T, phase: &mut Phase, mut msg: Value) -> Option<Value> {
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
        "tools/list" => json!({"tools":server.list()}),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Some(error(id, -32602, "missing tool name"));
            };
            if !server.supports(name) {
                return Some(error(id, -32602, "unknown tool"));
            }
            server.call(name, arguments.unwrap_or_else(|| json!({})))
        }
        _ => return Some(error(id, -32601, "method not found")),
    };
    if matches!(method, "initialize" | "server/discover")
        && let Some(instructions) = T::INSTRUCTIONS
    {
        result["instructions"] = json!(instructions);
    }
    if modern {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({"io.modelcontextprotocol/serverInfo":{"name":"hunin","version":env!("CARGO_PKG_VERSION")}});
    }
    let mut reply = json!({"jsonrpc":"2.0","id":id});
    reply["result"] = result;
    Some(reply)
}

pub fn serve(server: impl Tools) -> Result<()> {
    #[cfg(windows)]
    hunin_platforms::process::isolate_stdio()?;
    let mut phase = Phase::New;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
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
        let response = if size as u64 > MAX_LINE {
            if !line.ends_with(b"\n") {
                input.skip_until(b'\n')?;
            }
            Some(error(&Value::Null, -32600, "request exceeds 6 MiB"))
        } else {
            match hunin_core::knowledge::parse_envelope(&line) {
                Ok(msg) => respond(&server, &mut phase, msg),
                Err(_) => Some(error(&Value::Null, -32700, "parse error")),
            }
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut output, &response)?;
            writeln!(output)?;
            output.flush()?;
        }
    }
    Ok(())
}

impl Tools for hunin_app::sidecar::Server {
    const INSTRUCTIONS: Option<&'static str> = Some(
        "hunin is your project's performance engineering workspace. \
         use prior evidence to inform designs, edits and reviews. \
         choose built-in or custom measurements for unresolved questions. \
         keep decisions with their evidence so another agent can continue.",
    );

    fn list(&self) -> Vec<Value> {
        hunin_app::sidecar::list()
    }
    fn supports(&self, name: &str) -> bool {
        hunin_app::sidecar::names().any(|tool| tool == name)
    }
    fn call(&self, name: &str, args: Value) -> Value {
        self.call(name, args)
    }
}

pub fn config() -> Result<Option<std::path::PathBuf>> {
    if let Some(path) = std::env::var_os("HUNIN_CONFIG") {
        return Ok(Some(path.into()));
    }
    let path = std::env::home_dir()
        .ok_or("cannot find user home. specify an explicit configuration path and data_root")?
        .join(".config/hunin/config.json");
    // only an absent default selects built-ins. a dangling link is a broken configuration.
    match std::fs::symlink_metadata(&path) {
        Ok(_) => Ok(Some(path)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
