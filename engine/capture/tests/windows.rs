#![cfg(windows)]

use hunin_capture::{preview, record};
use serde_json::{Value, json};

fn attach(sources: Value) -> Vec<Value> {
    let plan = json!({"pid":std::process::id(),"sources":sources,"duration_ms":200});
    let offer = preview(&plan).unwrap();
    let mut rows = vec![];
    record(
        &plan,
        &offer,
        &mut |_, row| {
            rows.push(row);
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    rows
}

#[test]
fn own_job_and_thread_membership_have_distinct_scopes() {
    let rows = attach(json!(["process", "threads"]));
    let process = rows.iter().find(|r| r["name"] == "cpu_time").unwrap();
    let native = &process["native"];
    assert!(native["job"]["member"].is_boolean());
    assert!(native["job"]["identity"].is_null());
    assert!(native["processors"]["system_times"]["kernel_including_idle"].is_u64());
    assert!(
        native["processors"]["active_processors_all_groups"]
            .as_u64()
            .unwrap()
            > 0
    );
    let thread = rows
        .iter()
        .find(|r| r["name"] == "thread_cpu_time")
        .unwrap();
    assert_eq!(thread["target"], process["target"]);
    assert_eq!(thread["scope"], "thread");
    assert!(thread["cycles"].is_u64());
    assert!(thread["affinity"]["mask"].is_u64());
    assert_eq!(
        thread["worker"],
        format!("{}:{}", thread["tid"], thread["creation_filetime"])
    );
}
