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

#[path = "../support/producer.rs"]
mod producer;
use producer::{discover, measure, open, runs};

fn recover(path: &Path, key: Value) -> Value {
    producer::finish(
        path,
        producer::invoke(
            path,
            "hunin_open",
            json!({"project":key["project"],"lookup":{"request_id":key["request_id"]}}),
        ),
    )
}
