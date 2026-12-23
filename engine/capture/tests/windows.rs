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
fn selected_loopback_bindings_are_passive_and_have_no_queue_or_traffic_claims() {
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream, UdpSocket},
        time::Duration,
    };
    for host in ["127.0.0.1:0", "[::1]:0"] {
        let listener = match TcpListener::bind(host) {
            Ok(s) => s,
            Err(e) if host.starts_with('[') && matches!(e.raw_os_error(), Some(10047 | 10049)) => {
                eprintln!("IPv6 loopback unavailable: {e}");
                continue;
            }
            Err(e) => panic!("loopback bind failed: {e}"),
        };
        let local = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(local).unwrap();
        let (mut server, peer) = listener.accept().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let udp = UdpSocket::bind(host).unwrap();
        let second = UdpSocket::bind(host).unwrap();
        udp.connect(second.local_addr().unwrap()).unwrap();
        client.write_all(b"private-test-data").unwrap();
        let rows = attach(json!(["windows.sockets"]));
        let mut buf = [0; 17];
        server.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"private-test-data");
        assert!(
            !serde_json::to_string(&rows)
                .unwrap()
                .contains("private-test-data")
        );
        let summary = rows
            .iter()
            .find(|r| r["name"] == "socket_snapshot" || r["name"] == "sockets_incomplete")
            .unwrap();
        assert_eq!(summary["quantity"], "gauge");
        assert_eq!(summary["units"]["observed_endpoints"], "endpoints");
        let endpoints = rows
            .iter()
            .filter(|r| r["name"] == "socket_endpoint")
            .collect::<Vec<_>>();
        for row in &endpoints {
            assert_eq!(row["pid"], std::process::id());
            assert_eq!(row["owner_pid"], row["pid"]);
            assert!(row.get("quantity").is_none() && row.get("value").is_none());
        }
        assert!(endpoints.iter().any(|r| r["state"] == "listen"
            && r["local_address"] == local.ip().to_string()
            && r["local_port"] == local.port()
            && r["remote_port"].is_null()));
        assert!(endpoints.iter().any(|r| r["state"] == "established"
            && r["local_port"] == local.port()
            && r["remote_port"] == peer.port()
            && r["remote_address"] == peer.ip().to_string()));
        assert!(endpoints.iter().any(|r| r["protocol"] == "udp"
            && r["local_port"] == udp.local_addr().unwrap().port()
            && r["remote_address"].is_null()
            && r["remote_port"].is_null()));
    }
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
    for invalid in [
        json!([]),
        json!([1, 1]),
        json!([-1]),
        json!(["1"]),
        json!([4294967296_u64]),
    ] {
        plan["etw_pmcs"] = invalid;
        assert!(preview(&plan).is_err());
    }
    plan["etw_pmcs"] = json!([1]);
    plan.as_object_mut().unwrap().remove("etw_io");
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
    let mut plan = json!({"argv":[exe,args[0],args[1],args[2]],"env":{"WINDOWS_ETW_ACTOR":"root"},
        "sources":["process","windows.etw"],"descendants":true,"interval_ms":20,"preparation_ms":15000,
        "etw_scope":"system","etw_io":true,"checks":{"exit_code":0}});
    if let Ok(selected) = std::env::var("HUNIN_TEST_ETW_PMCS") {
        plan["etw_pmcs"] = serde_json::from_str(&selected).unwrap();
    }
    let reviewed = preview(&plan).unwrap();
    assert_eq!(reviewed["admissible"], true, "{}", reviewed["sources"]);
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
    if plan.get("etw_pmcs").is_some() {
        assert!(first[0]["pmc"]["matching_width"].as_u64().unwrap() > 0);
        assert!(first.iter().any(|r| r["kind"] == "windows.etw.pmc"
            && r["scope"] == "logical_processor"
            && r["requested_sources"] == plan["etw_pmcs"]
            && r.get("target").is_none()));
    }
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
    let power = &readings.first().unwrap()["power"];
    if power["ac_line_status"].is_u64() {
        assert_eq!(power["scope"], "system");
        if power["ac_line_status"] == 255 {
            assert!(power["ac_online"].is_null())
        }
    } else {
        assert!(!power["unavailable"].is_null());
    }
    let frequency = &readings.first().unwrap()["frequency"];
    if frequency["processors"].is_array() {
        assert_eq!(frequency["unit"], "MHz");
        assert_eq!(frequency["scope"], "system logical processors");
    } else {
        assert!(!frequency["unavailable"].is_null());
    }
}
