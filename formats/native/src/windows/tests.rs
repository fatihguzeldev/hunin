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

#[test]
fn file_requests_disk_completions_and_status_remain_distinct() {
    use super::io::{DISK, FILE};
    let mut rows = fixture();
    let mut file = header(FILE, 67, 20);
    file.version = 3;
    let packed = |words: &[u32]| {
        words
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>()
    };
    let payload = packed(&[4096, 0, 9, 0, 101, 0, 51, 0, 11, 2048, 7]);
    let read = file.decode(&payload).unwrap().unwrap();
    assert_eq!(read["requested_bytes"], 2048);
    assert_eq!(read["tid"], 11);
    assert_eq!(read["file_object"], 101);
    rows.extend([
        event(FILE, 64, 19, &[18, 0, 11, 0, 101, 0, 0, 0, 0, 97]),
        read,
        event(DISK, 12, 21, &[9, 0, 11]),
        event(
            DISK,
            10,
            31,
            &[2, 8, 4096, 0, 8192, 0, 101, 0, 9, 0, 8, 0, 11],
        ),
        event(FILE, 76, 33, &[9, 0, 0, 0, 0xc0000120]),
        event(FILE, 66, 34, &[10, 0, 11, 0, 101, 0, 51, 0]),
        event(FILE, 67, 40, &[0, 0, 9, 0, 11, 0, 101, 0, 51, 0, 100, 1]),
    ]);
    let result = project(rows, report(), &binding()).unwrap();
    let disk = &result[9];
    assert_eq!(disk["init_record"], 7);
    assert_eq!(disk["transfer_bytes"], 4096);
    assert_eq!(disk["response_ns"], 800);
    assert_eq!(disk["elapsed_ns"], 1000);
    assert_eq!(disk["submitter"], "windows:10:filetime:20000");
    let end = &result[10];
    assert_eq!(end["init_record"], 6);
    assert_eq!(end["elapsed_ns"], 1300);
    assert_eq!(end["nt_status"], 0xc0000120u32);
    assert_eq!(result[7]["create_record"], 5);
    assert!(result[12].get("create_record").is_none());
}

#[test]
fn socket_endpoints_use_network_order_and_bounded_connection_identity() {
    use super::io::{TCP, UDP};
    let mut rows = fixture();
    let flow = [10, 80, 0x0100007f, 0x0101a8c0, 0x5000bb01];
    let tcp = |op, t, extra: &[u32]| event(TCP, op, t, &[&flow[..], extra, &[90, 27, 0]].concat());
    rows.extend([
        tcp(12, 20, &[0, 0, 100, 0]),
        tcp(10, 23, &[200, 220]),
        tcp(14, 24, &[]),
        tcp(13, 25, &[]),
        tcp(11, 26, &[]),
        event(
            UDP,
            27,
            27,
            &[
                10, 90, 0, 0, 0, 0x01000000, 0, 0, 0, 0x02000000, 0x35005000, 55, 9,
            ],
        ),
    ]);
    let result = project(rows, report(), &binding()).unwrap();
    let send = &result[7];
    assert_eq!(send["destination"], "127.0.0.1");
    assert_eq!(send["source_address"], "192.168.1.1");
    assert_eq!(send["destination_port"], 443);
    assert_eq!(send["source_port"], 80);
    assert_eq!(send["reported_bytes"], 80);
    assert_eq!(send["connection_record"], 5);
    assert_eq!(result[8]["name"], "retransmit");
    assert!(result[10].get("connection_record").is_none());
    assert_eq!(result[11]["source_address"], "::2");
    assert_eq!(result[11]["destination"], "::1");
    assert_eq!(result[11]["protocol"], "UDP");
    assert!(header(TCP, 10, 12).decode(&[0; 16]).is_err());
}

#[test]
fn ambiguity_or_loss_cannot_pair_distinct_disk_requests() {
    use super::io::DISK;
    let mut rows = fixture();
    rows.extend([
        event(DISK, 12, 21, &[9, 0, 11]),
        event(DISK, 12, 22, &[9, 0, 11]),
        event(DISK, 10, 25, &[1, 0, 4096, 0, 0, 0, 100, 0, 9, 0, 2, 0, 11]),
    ]);
    let result = project(rows.clone(), report(), &binding()).unwrap();
    assert!(result.last().unwrap().get("init_record").is_none());
    rows.remove(6);
    let mut summary = report();
    summary["events_lost"] = json!(1);
    let result = project(rows, summary, &binding()).unwrap();
    let last = result.last().unwrap();
    assert!(last.get("init_record").is_none());
    assert_eq!(last["response_ns"], 200);
}

#[test]
fn malformed_io_only_prevents_the_affected_links() {
    use super::io::DISK;
    let mut rows = fixture();
    rows.push(event(DISK, 12, 21, &[9, 0, 11]));
    rows.push(event(
        DISK,
        10,
        25,
        &[1, 0, 4096, 0, 0, 0, 100, 0, 9, 0, 2, 0, 11],
    ));
    let mut summary = report();
    summary["malformed_io"] = json!(1);
    let result = project(rows, summary, &binding()).unwrap();
    assert_eq!(result[0]["lost"], true);
    assert!(result.last().unwrap()["init_record"].is_null());
    assert_eq!(sample(&result)["stack"][0]["build"], "one:1");
}

#[test]
fn switch_counters_stay_processor_scoped_even_when_a_thread_is_identified() {
    let mut input = fixture();
    let mut binding = binding();
    binding["pmc"] = json!({"armed_qpc":4,"source_ids":[6,3]});
    let mut switch = event(THREAD, 36, 8, &[11, 0, 0, 0, 0, 0]);
    switch["pmc_counts"] = json!([90, 20]);
    input.push(switch);
    input.push(event(THREAD, 36, 4, &[0, 11, 0, 0, 0, 0]));
    let rows = project(input.clone(), report(), &binding).unwrap();
    assert_eq!(rows[0]["lost"], false);
    assert_eq!(rows[0]["pmc"]["matching_width"], 1);
    let cpu = rows.last().unwrap();
    assert_eq!(cpu["raw_counts"], json!([90, 20]));
    assert_eq!(cpu["scope"], "logical_processor");
    assert_eq!(cpu["requested_sources"], json!([6, 3]));
    assert!(cpu.get("target").is_none() && cpu.get("worker").is_none());
    let switch = &rows[1 + cpu["switch_record"].as_u64().unwrap() as usize];
    assert_eq!(switch["target"], binding["root"]["target"]);
    assert_eq!(switch["qpc"], cpu["qpc"]);
    assert!(switch.get("pmc_counts").is_none());
    let unbound = project(input.clone(), report(), &Value::Null).unwrap();
    assert!(unbound.last().unwrap().get("requested_sources").is_none());
    input.push(event(THREAD, 36, 9, &[11, 0, 0, 0, 0, 0]));
    binding["pmc"]["source_ids"] = json!([6]);
    let rows = project(input, report(), &binding).unwrap();
    assert_eq!(rows[0]["lost"], true);
    assert_eq!(rows[0]["pmc"]["missing"], 1);
    assert_eq!(rows[0]["pmc"]["invalid"], 1);
    assert_eq!(rows[0]["joined_samples"], 1);
    assert!(rows.last().unwrap().get("requested_sources").is_none());
}

#[test]
fn migration_needs_a_matching_lifetime_and_an_observed_switch_out() {
    let mut rows = fixture();
    let mut arrival = event(THREAD, 36, 60, &[11, 0, 0, 0, 0, 0]);
    arrival["cpu"] = json!(2);
    rows.extend([
        event(THREAD, 36, 20, &[11, 0, 0, 0, 0, 0]),
        event(THREAD, 36, 30, &[0, 11, 0, 0, 0, 0]),
        event(THREAD, 50, 50, &[11, 0]),
        arrival,
    ]);
    let observed = project(rows.clone(), report(), &binding()).unwrap();
    let last = observed.last().unwrap();
    assert_eq!(last["migrated"], true);
    assert_eq!(last["switch_out_cpu"], 1);
    assert_eq!(last["off_cpu_ns"], 3000);
    assert_eq!(last["ready_to_run_ns"], 1000);
    rows.remove(6);
    let missing = project(rows.clone(), report(), &binding()).unwrap();
    let last = missing.last().unwrap();
    assert!(last["scheduling_gap"].is_string());
    assert!(last.get("off_cpu_ns").is_none() && last.get("ready_to_run_ns").is_none());
    assert_eq!(missing[0]["scheduling_conflicts"], 1);
    assert_eq!(missing[0]["joined_samples"], 1);
    let mut loss = report();
    loss["events_lost"] = json!(1);
    let lost = project(rows, loss, &binding()).unwrap();
    assert!(lost.last().unwrap()["scheduling_gap"].is_string());
}

#[test]
fn reused_tcp_ids_require_endpoints_and_an_unambiguous_boundary() {
    use super::io::TCP;
    let mut rows = fixture();
    let packet = |op, t, extra: &[u32]| {
        event(
            TCP,
            op,
            t,
            &[
                &[10, 80, 0x0100007f, 0x0101a8c0, 0x5000bb01][..],
                extra,
                &[90, 27, 0],
            ]
            .concat(),
        )
    };
    let mut reverse = packet(11, 21, &[]);
    reverse["destination"] = json!("192.168.1.1");
    reverse["source_address"] = json!("127.0.0.1");
    reverse["source_port"] = json!(443);
    reverse["destination_port"] = json!(80);
    let mut changed = packet(11, 22, &[]);
    changed["destination_port"] = json!(4321);
    rows.extend([
        packet(12, 20, &[0, 0, 100, 0]),
        reverse,
        changed,
        packet(11, 23, &[]),
        packet(12, 24, &[0, 0, 100, 0]),
        packet(12, 24, &[0, 0, 100, 0]),
        packet(11, 25, &[]),
    ]);
    let rows = project(rows, report(), &binding()).unwrap();
    assert_eq!(rows[7]["connection_record"], 5);
    assert!(rows[8]["connection_uncertain"].is_string());
    assert!(rows[9].get("connection_record").is_none());
    assert!(rows[11]["connection_uncertain"].is_string());
    assert!(rows[12].get("connection_record").is_none());
}
