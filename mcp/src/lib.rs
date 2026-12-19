mod numbers;
mod reply;
mod stdio;

use serde_json::Value;
use std::{path::PathBuf, time::Instant};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn serve(settings: Option<PathBuf>) -> Result<()> {
    let path = match settings {
        Some(path) => Some(path),
        None => hunin_app::sidecar::config()?,
    };
    stdio::serve(hunin_app::sidecar::Server::new(
        path,
        std::env::current_exe()?,
    )?)
}

pub fn call(server: &hunin_app::sidecar::Server, name: &str, args: Value) -> Value {
    call_at(server, name, args, Instant::now())
}

fn call_at(
    server: &hunin_app::sidecar::Server,
    name: &str,
    mut args: Value,
    received: Instant,
) -> Value {
    let result = numbers::decode(&mut args)
        .and_then(|()| {
            let op = name.strip_prefix("hunin_").ok_or("unknown tool")?;
            Ok(server.request_at(op, args, received))
        })
        .unwrap_or_else(hunin_app::sidecar::error);
    reply::render(result)
}

pub fn list() -> Vec<Value> {
    hunin_app::sidecar::operations().map(|tool| serde_json::json!({
        "name": tool.name,
        "description": tool.purpose,
        "inputSchema": tool.schema,
        "annotations": {
            "readOnlyHint": tool.read,
            "destructiveHint": matches!(tool.name, "hunin_maintain" | "hunin_control" | "hunin_configure")
        }
    })).collect()
}

#[test]
fn listing_fits_discovery_budget() {
    let tools = list();
    assert_eq!(tools.len(), 11);
    assert!(serde_json::to_vec(&tools).unwrap().len() <= 16384);
}
