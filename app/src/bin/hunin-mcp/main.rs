mod profiles;
mod tools;

use hunin_core::project::Project;
use hunin_runtimes::RuntimeKind;
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const VERSION: &str = "2025-11-25";
const MAX_LINE: u64 = 1024 * 1024;

struct Server {
    project: Project,
    runtime: RuntimeKind,
    executable: PathBuf,
    workload: PathBuf,
}

#[derive(PartialEq)]
enum Phase {
    New,
    Initializing,
    Ready,
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn respond(server: &Server, phase: &mut Phase, msg: Value) -> Option<Value> {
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
    let result = match method {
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
        _ if *phase != Phase::Ready => {
            return Some(error(id, -32600, "complete initialization first"));
        }
        "tools/list" => json!({"tools":tools::list(server.runtime)}),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Some(error(id, -32602, "missing tool name"));
            };
            if !tools::list(server.runtime)
                .iter()
                .any(|t| t["name"] == name)
            {
                return Some(error(id, -32602, "unknown tool"));
            }
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            tools::call(server, name, args)
        }
        _ => return Some(error(id, -32601, "method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let (runtime, project, root, executable, workload) = match args.as_slice() {
        [root, node, workload] => (RuntimeKind::Node, "node-mcp", root, node, workload),
        [flag, root, python, workload] if flag.as_os_str() == "--cpython" => {
            (RuntimeKind::CPython, "cpython-mcp", root, python, workload)
        }
        [flag, root, go, workload] if flag.as_os_str() == "--go" => {
            (RuntimeKind::Go, "go-mcp", root, go, workload)
        }
        [flag, root, java, workload] if flag.as_os_str() == "--java" => {
            (RuntimeKind::HotSpot, "java-mcp", root, java, workload)
        }
        _ => {
            return Err(
                "usage: hunin-mcp [--cpython|--go|--java] DATA_ROOT EXECUTABLE WORKLOAD".into(),
            );
        }
    };
    if !executable.is_file() || !workload.is_file() {
        return Err("provide an existing executable and workload file".into());
    }
    let server = Server {
        runtime,
        // Resolving a python symlink would bypass its virtual environment.
        executable: if runtime == RuntimeKind::CPython {
            std::path::absolute(executable)?
        } else {
            executable.canonicalize()?
        },
        workload: workload.canonicalize()?,
        project: Project::create(root, project)?,
    };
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
            Some(error(&Value::Null, -32600, "request exceeds 1 MiB"))
        } else {
            match serde_json::from_slice(&line) {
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
