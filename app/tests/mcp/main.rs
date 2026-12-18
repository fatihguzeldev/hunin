mod node;
mod protocol;
mod python;
mod sampled;
#[path = "../support/stdio.rs"]
mod stdio;

use serde_json::{Value, json};
use std::process::Command;

use tempfile::TempDir;

fn server(dir: &TempDir) -> Command {
    let node =
        std::env::var_os("HUNIN_NODE").unwrap_or_else(|| std::env::current_exe().unwrap().into());
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hunin-mcp"));
    cmd.arg(dir.path())
        .arg(node)
        .arg(dir.path().join("workload.cjs"));
    cmd
}

fn call(dir: &TempDir, name: &str, args: Value) -> Value {
    stdio::call(server(dir), name, &args)
}
