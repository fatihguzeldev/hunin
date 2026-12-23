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
