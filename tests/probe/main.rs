mod cli;
mod collectors;
mod custom;
mod profiles;
#[path = "../../app/tests/support/python.rs"]
mod python;
#[path = "../support/stdio.rs"]
mod stdio;

use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn call(config: &Path, name: &str, args: Value) -> Value {
    let mut cmd = stdio::cli();
    cmd.arg(config);
    stdio::call(cmd, name, &args)
}
