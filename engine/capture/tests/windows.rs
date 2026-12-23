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
    if native["job"]["member"] == true {
        assert!(native["job"]["shared_limits"].is_object());
    }
    assert!(native["limits"]["working_set"].is_object());
    assert!(native["limits"]["power_throttling"].is_object());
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

#[test]
fn loaded_modules_include_the_test_image() {
    let rows = attach(json!(["windows.images"]));
    let name = std::env::current_exe().unwrap();
    let main = rows
        .iter()
        .find(|r| {
            r["image"]["path"]
                .as_str()
                .is_some_and(|p| std::path::Path::new(p).file_name() == name.file_name())
        })
        .unwrap();
    assert_eq!(main["name"], "module_present");
    assert_eq!(main["mapping"], main["image"]["base"]);
    assert_eq!(main["image"]["size"], main["image"]["pe"]["image_size"]);
    assert_eq!(main["image"]["pe"]["architecture"], std::env::consts::ARCH);
}

#[test]
fn system_wide_tracing_is_never_implicitly_authorized() {
    let mut plan = json!({"pid":std::process::id(),"sources":["windows.etw"]});
    assert_eq!(preview(&plan).unwrap()["admissible"], false);
    plan["sources"] = json!(["process",{"id":"windows.etw","optional":true}]);
    let offer = preview(&plan).unwrap();
    assert_eq!(offer["admissible"], true);
    assert_eq!(offer["sources"][1]["available"], false);
    plan["etw_scope"] = json!("system");
    let offer = preview(&plan).unwrap();
    assert_eq!(offer["sources"][1]["available"], true);
    assert_eq!(offer["sources"][1]["format"], "windows-etl");
    assert_eq!(offer["sources"][1]["etw_io"], false);
    plan["etw_io"] = json!(true);
    assert_eq!(preview(&plan).unwrap()["sources"][1]["etw_io"], true);
    plan.as_object_mut().unwrap().remove("etw_scope");
    assert!(preview(&plan).is_err());
}

#[test]
#[ignore = "requires permission to trace all local processes, file activity and network endpoints"]
fn windows_etw_roundtrip() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::{
        collections::BTreeSet,
        io::Write,
        process::Command,
        time::{Duration, Instant},
    };
    let exe = std::env::current_exe().unwrap();
    let args = ["--ignored", "--exact", "windows_etw_roundtrip"];
    let actor = |role: &str| {
        Command::new(&exe)
            .args(args)
            .env("WINDOWS_ETW_ACTOR", role)
            .spawn()
            .unwrap()
    };
    if let Ok(role) = std::env::var("WINDOWS_ETW_ACTOR") {
        let child = (role == "root").then(|| actor("child"));
        let mut output = tempfile::tempfile().unwrap();
        output.write_all(&[9; 65536]).unwrap();
        output.sync_all().unwrap();
        let since = Instant::now();
        let mut count = 0u64;
        while since.elapsed() < Duration::from_millis(if role == "unrelated" { 1200 } else { 450 })
        {
            count = std::hint::black_box(count + 1);
        }
        assert!(count > 0);
        if let Some(mut child) = child {
            assert!(child.wait().unwrap().success())
        }
        return;
    }
    let plan = json!({"argv":[exe,args[0],args[1],args[2]],"env":{"WINDOWS_ETW_ACTOR":"root"},
        "sources":["process","windows.etw"],"descendants":true,"interval_ms":20,"preparation_ms":15000,
        "etw_scope":"system","etw_io":true,"checks":{"exit_code":0}});
    let reviewed = preview(&plan).unwrap();
    let mut unrelated = actor("unrelated");
    let mut members = BTreeSet::new();
    let mut trace = None;
    let result = record(
        &plan,
        &reviewed,
        &mut |source, row| {
            if source == "process" && row["name"] == "cpu_time" {
                members.insert(row["pid"].as_u64().unwrap());
            }
            if source == "windows.etw" && row["artifact"]["format"] == "windows-etl" {
                assert!(trace.replace(row).is_none(), "duplicate ETL");
            }
            Ok(())
        },
        &mut || Ok(None),
    );
    assert!(unrelated.wait().unwrap().success());
    let summary = result.unwrap();
    let root = summary["execution"]["pid"].as_u64().unwrap();
    assert_eq!(summary["execution"]["exit_code"], 0);
    assert!(members.contains(&root));
    assert!(members.len() >= 2, "missed the child");
    assert!(!members.contains(&(unrelated.id() as u64)));
    let original = &trace.unwrap()["artifact"];
    let bytes = STANDARD
        .decode(original["base64"].as_str().unwrap())
        .unwrap();
    let first = hunin_native_formats::windows::etl(&bytes, original.get("bindings")).unwrap();
    assert_eq!(first[0]["lost"], false);
    let count = first[0]["events"].clone();
    assert!(first.iter().any(|r| r["name"] == "CSwitch"));
    assert!(
        first
            .iter()
            .any(|r| r["kind"] == "windows.etw.file" && r["pid"] == root && r["name"] == "write")
    );
    assert!(first.iter().any(|r| r["pid"] == root
        && r["kind"] == "windows.etw.sample"
        && r["stack"].as_array().is_some_and(|s| !s.is_empty())));
    assert!(
        first
            .iter()
            .any(|r| r["pid"] == unrelated.id() && r["target"] != summary["execution"]["target"])
    );
    drop(first);
    let reopened = hunin_native_formats::windows::etl(&bytes, None).unwrap();
    assert_eq!(reopened[0]["events"], count);
    assert!(
        reopened
            .iter()
            .any(|r| r["pid"] == root && r["kind"] == "windows.etw.sample")
    );
}

#[test]
fn profile_discovery_and_frequency_keep_their_system_scope() {
    let inventory = hunin_capture::discover();
    let sources = &inventory["host"]["profile_sources"];
    assert_eq!(sources["session_started"], false);
    assert!(
        sources["sources"].is_array()
            || sources["unavailable"].is_object()
            || sources["unavailable"].is_string()
    );
    let readings = attach(json!(["hardware"]));
    let frequency = &readings.first().unwrap()["frequency"];
    if frequency["processors"].is_array() {
        assert_eq!(frequency["unit"], "MHz");
        assert_eq!(frequency["scope"], "system logical processors");
    } else {
        assert!(!frequency["unavailable"].is_null());
    }
}
