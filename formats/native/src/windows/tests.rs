use super::{events::*, trace::project};
use serde_json::{Value, json};

fn header(provider: u128, opcode: u8, ticks: u64) -> Header {
    Header {
        provider,
        opcode,
        ticks,
        version: 2,
        width: 8,
        pid: 888,
        tid: 999,
        cpu: 1,
    }
}

fn event(provider: u128, opcode: u8, t: u64, payload: &[u32]) -> Value {
    let bytes = payload
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect::<Vec<_>>();
    header(provider, opcode, t).decode(&bytes).unwrap().unwrap()
}

fn image(op: u8, t: u64) -> Value {
    event(
        IMAGE,
        op,
        t,
        &[0x10000, 0, 0x1000, 0, 10, 7, 42, 0, 0, 0, 0, 0, 0, 0, 97],
    )
}

fn fixture() -> Vec<Value> {
    vec![
        event(PROCESS, 1, 1, &[100, 0, 10, 1, 2, 0]),
        event(THREAD, 1, 2, &[10, 11]),
        image(10, 3),
        event(PERF, 46, 10, &[0x10080, 0, 11, 123]),
        event(STACK, 32, 15, &[10, 0, 10, 11, 0x10080, 0, 0x10010, 0]),
    ]
}

fn report() -> Value {
    json!({"qpc_frequency":10_000_000,"events_lost":0,"buffers_lost":0,"malformed":0,"finalized":true})
}

fn binding() -> Value {
    json!({"root":{"pid":10,"target":"windows:10:filetime:20000"},"anchor":[400,3],
           "snapshot":{"start":5,"end":6,"images":[{"base":0x10000,"size":0x1000,"pe":{"time_date_stamp":42,"build":"one:1"}}]}})
}

fn sample(rows: &[Value]) -> &Value {
    rows.iter()
        .find(|r| r["kind"] == "windows.etw.sample")
        .unwrap()
}

#[test]
fn payload_owner_and_original_qpc_take_precedence_over_callback_context() {
    let mut rows = fixture();
    rows.reverse();
    let result = project(rows, report(), &binding()).unwrap();
    let row = sample(&result);
    assert_eq!(row["pid"], 10);
    assert_eq!(row["header_pid"], 888);
    assert_eq!(row["target"], "windows:10:filetime:20000");
    assert_eq!(row["time_ns"], 600);
    assert_eq!(row["alignment_uncertainty_ns"], 3);
    assert_eq!(row["unused_count"], 123);
    assert_eq!(row["value"], 1);
    assert_eq!(row["stack"][0]["offset"], 16);
    assert_eq!(row["stack"][1]["address"], 0x10080);
    assert_eq!(row["stack"][1]["module"], "a");
    assert_eq!(row["stack"][1]["build"], "one:1");
    let imported = project(fixture(), report(), &Value::Null).unwrap();
    assert!(sample(&imported)["time_ns"].is_null());
    assert!(sample(&imported)["stack"][1]["build"].is_null());
}

#[test]
fn no_stack_match_across_process_thread_or_image_reuse() {
    for boundary in [
        vec![
            event(PROCESS, 2, 11, &[100, 0, 10, 1, 2, 0]),
            event(PROCESS, 1, 12, &[101, 0, 10, 1, 2, 0]),
        ],
        vec![
            event(THREAD, 2, 11, &[10, 11]),
            event(THREAD, 1, 12, &[10, 11]),
        ],
        vec![image(2, 11), image(10, 12)],
        vec![image(2, 15)],
        vec![event(THREAD, 1, 10, &[10, 11])],
        vec![fixture()[3].clone()],
        vec![fixture()[4].clone()],
    ] {
        let mut rows = fixture();
        rows.extend(boundary);
        let result = project(rows, report(), &binding()).unwrap();
        assert_eq!(sample(&result)["stack"], json!([]));
        assert_eq!(sample(&result)["address"], 0x10080);
        assert!(sample(&result)["unmatched"].is_string());
    }
    for (field, value) in [("pid", 12), ("event_qpc", 9), ("tid", 4)] {
        let mut rows = fixture();
        rows[4][field] = json!(value);
        let result = project(rows, report(), &binding()).unwrap();
        assert_eq!(sample(&result)["stack"], json!([]));
    }
}

#[test]
fn reload_at_same_base_cannot_inherit_build_even_with_matching_path() {
    let mut rows = fixture();
    rows.extend([image(2, 7), image(10, 8)]);
    let result = project(rows, report(), &binding()).unwrap();
    assert_eq!(sample(&result)["stack"][1]["offset"], 128);
    assert!(sample(&result)["stack"][1]["build"].is_null());
}

#[test]
fn lost_events_and_partial_shutdown_remove_derived_associations_only() {
    for (field, value) in [
        ("events_lost", json!(1)),
        ("buffers_lost", json!(1)),
        ("finalized", json!(false)),
        ("read_error", json!("cancelled")),
        ("malformed", json!(1)),
    ] {
        let mut summary = report();
        summary[field] = value;
        let result = project(fixture(), summary, &binding()).unwrap();
        assert_eq!(result[0]["lost"], true);
        assert_eq!(sample(&result)["stack"], json!([]));
        assert!(sample(&result)["pid"].is_null());
        assert_eq!(result.last().unwrap()["addresses_leaf_first"][0], 0x10080);
    }
}

#[test]
fn switches_pair_by_cpu_and_thread_lifetime() {
    let mut rows = fixture();
    rows.extend([
        event(THREAD, 50, 20, &[11, 0]),
        event(THREAD, 36, 30, &[11, 9, 0, 0, 51, 0]),
        event(THREAD, 36, 60, &[9, 11, 0, 3, 0, 0]),
    ]);
    let result = project(rows.clone(), report(), &binding()).unwrap();
    assert_eq!(result[7]["ready_to_run_ns"], 1000);
    assert_eq!(result[8]["previous_running_ns"], 3000);
    assert_eq!(result[8]["old_wait_reason"], 3);
    rows.extend([
        event(THREAD, 1, 25, &[10, 11]),
        event(THREAD, 1, 40, &[20, 11]),
    ]);
    let result = project(rows, report(), &binding()).unwrap();
    assert!(
        result
            .iter()
            .all(|r| r.get("ready_to_run_ns").is_none() && r.get("previous_running_ns").is_none())
    );
}

#[test]
fn invalid_or_unknown_payload_layouts_do_not_produce_stack_candidates() {
    let stack = header(STACK, 32, 1);
    for size in [0, 15, 16, 17, 20, 24 + 8 * 192] {
        assert!(stack.decode(&vec![0; size]).is_err())
    }
    let mut profile = header(PERF, 46, 10);
    profile.width = 4;
    let row = profile
        .decode(&[255, 255, 255, 255, 11, 0, 0, 0, 1, 0, 0, 0])
        .unwrap()
        .unwrap();
    assert_eq!(row["address"], u32::MAX);
    profile.version = 99;
    assert!(profile.decode(&[0; 12]).is_err());
    assert!(header(IMAGE, 10, 10).decode(&[0; 56]).is_err());
    assert!(header(THREAD, 36, 10).decode(&[0; 23]).is_err());
}

#[test]
fn missing_or_rejected_images_do_not_hide_the_verified_process() {
    let mut rows = fixture();
    rows.retain(|r| r["kind"] != "windows.etw.image");
    let result = project(rows, report(), &binding()).unwrap();
    assert_eq!(sample(&result)["target"], "windows:10:filetime:20000");
    assert!(sample(&result)["stack"][0]["build"].is_null());
    let mut invalid = binding();
    invalid["snapshot"]["images"][0]["base"] = json!("invalid");
    let result = project(fixture(), report(), &invalid).unwrap();
    assert!(sample(&result)["stack"][0]["build"].is_null());
    let mut truncated = header(THREAD, 1, 10);
    truncated.version = 3;
    assert!(truncated.decode(&[0; 8]).is_err());
}

#[test]
fn changed_debug_inputs_cannot_name_frames() {
    let mut bound = binding();
    bound["pdb_inputs"] = json!([{"sha256":"old"}]);
    bound["pdb_data"] = json!(["eA=="]);
    let result = project(fixture(), report(), &bound).unwrap();
    assert_eq!(
        result[0]["symbols"][0]["reason"],
        "PDB changed after preparation"
    );
    assert!(result[0]["bindings"].get("pdb_data").is_none());
    assert!(sample(&result)["stack"][0].get("name").is_none());
    assert!(result[1].get("stack").is_none());
}

// Clang and Rust's cross linker can generate real Windows debug data on
// the macOS runner. The produced executable is never started.
#[cfg(target_os = "macos")]
#[test]
fn cross_linked_cpp_symbols_require_the_exact_pe_guid_and_age() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    use std::{fs, path::Path, process::Command};

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let lib = Command::new("rustc")
        .args(["--print", "target-libdir"])
        .output()
        .unwrap();
    let lib = String::from_utf8(lib.stdout).unwrap();
    let linker = Path::new(lib.trim()).parent().unwrap().join("bin/rust-lld");
    fs::write(
        dir.join("probe.cpp"),
        r#"__declspec(noinline) unsigned measured(unsigned i) { return i*i+100; }
extern "C" unsigned start() {return measured(7);}
"#,
    )
    .unwrap();
    assert!(
        Command::new("clang")
            .current_dir(dir)
            .args([
                "--target=x86_64-pc-windows-msvc",
                "-c",
                "-g",
                "-gcodeview",
                "-O0",
                "-fno-stack-protector",
                "-ffreestanding",
                "probe.cpp",
                "-o",
                "probe.obj"
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(linker)
            .current_dir(dir)
            .args([
                "-flavor",
                "link",
                "/entry:start",
                "/subsystem:console",
                "/nodefaultlib",
                "/debug:full",
                "/out:probe.exe",
                "/pdb:probe.pdb",
                "/map",
                "probe.obj"
            ])
            .status()
            .unwrap()
            .success()
    );
    let exe = fs::read(dir.join("probe.exe")).unwrap();
    let codeview = exe.windows(4).position(|p| p == b"RSDS").unwrap() + 4;
    let guid = uuid::Uuid::from_bytes_le(exe[codeview..codeview + 16].try_into().unwrap());
    let age = u32::from_le_bytes(exe[codeview + 16..codeview + 20].try_into().unwrap());
    let bytes = fs::read(dir.join("probe.pdb")).unwrap();
    let map = fs::read_to_string(dir.join("probe.map")).unwrap();
    let symbol = map.lines().find(|s| s.contains("?measured@@")).unwrap();
    let va = u64::from_str_radix(symbol.split_whitespace().nth(2).unwrap(), 16).unwrap();
    let base = map
        .lines()
        .find(|s| s.contains("Preferred load address"))
        .unwrap();
    let rva = va - u64::from_str_radix(base.split_whitespace().last().unwrap(), 16).unwrap();
    let binding = json!({"pdb_inputs":[{"sha256":format!("{:x}",Sha256::digest(&bytes))}],"pdb_data":[STANDARD.encode(bytes)]});
    for (candidate, matches) in [(age, true), (age + 1, false)] {
        let mut rows = [
            json!({"stack":[{"build":format!("{guid}:{candidate}"),"generation":1,"offset":rva,"address":va}]}),
        ];
        let outcome = super::symbols::resolve(&mut rows, &binding);
        let f = &rows[0]["stack"][0];
        assert_eq!(f["address"], va);
        if matches {
            assert_eq!(outcome[0]["resolved_offsets"], 1, "{outcome}");
            assert!(f["name"].as_str().unwrap().contains("measured"));
            assert!(f["file"].as_str().unwrap().ends_with("probe.cpp"));
            assert_eq!(f["line"], 1);
        } else {
            assert!(outcome[0]["reason"].is_string());
            assert!(f.get("name").is_none());
        }
    }
}
