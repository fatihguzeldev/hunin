#![cfg(target_os = "linux")]

use hunin_capture::{preview, record};
use serde_json::{Value, json};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn observe() -> (Value, Vec<Value>, u32) {
    let (send, started) = mpsc::channel();
    let (stop, done) = mpsc::channel::<()>();
    let worker = thread::spawn(move || {
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as u32;
        send.send(tid).unwrap();
        let mut count = 0;
        while matches!(done.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(15) {
                count = std::hint::black_box(count + 1u64);
            }
            thread::sleep(Duration::from_millis(8));
        }
    });
    let tid = started.recv().unwrap();
    let plan = json!({"pid":std::process::id(),"sources":["process","threads",{"id":"linux.perf","optional":true}],
        "duration_ms":230,"interval_ms":3});
    let offer = preview(&plan).unwrap();
    assert_eq!(offer["sources"][2]["delivery"], "during_work");
    let mut rows = Vec::new();
    let result = record(
        &plan,
        &offer,
        &mut |_, row| {
            rows.push(row);
            Ok(())
        },
        &mut || Ok(None),
    );
    drop(stop);
    worker.join().unwrap();
    (result.unwrap(), rows, tid)
}

#[test]
fn process_and_thread_accounting_survive_restricted_perf_access() {
    let (result, rows, tid) = observe();
    assert!(rows.iter().any(|r| r["name"] == "cpu_time"));
    let worker = rows
        .iter()
        .find(|r| r["name"] == "thread_cpu_time" && r["tid"] == tid)
        .unwrap();
    assert!(worker["state"].is_string());
    assert!(worker["priority"].is_i64());
    assert!(worker["last_cpu"].is_u64());
    assert!(worker["policy"].is_u64());
    if std::path::Path::new("/proc/thread-self/schedstat").is_file() {
        assert_eq!(worker["scheduler"]["scope"], "thread");
        assert!(worker["scheduler"]["runtime_ns"].is_u64());
        assert!(worker["scheduler"]["runqueue_wait_ns"].is_u64());
    }
    let source = &result["sources"][2];
    eprintln!("perf outcome: {source}");
    if source["status"] == "failed" {
        let reason = source["reason"].as_str().unwrap();
        assert!(
            reason.contains("Permission denied")
                || reason.contains("Operation not permitted")
                || reason.contains("Function not implemented"),
            "{reason}"
        );
        assert!(!rows.iter().any(|r| r["name"] == "task_clock"));
    } else {
        assert!(
            rows.iter()
                .any(|r| r["name"] == "perf_summary" && r["tid"] == tid)
        );
    }
}

#[test]
#[ignore = "requires perf_event_open access including user callchains and context switches"]
fn linux_perf_busy_and_sleeping_worker() {
    let (result, rows, tid) = observe();
    let worker = rows
        .iter()
        .find(|r| r["name"] == "thread_cpu_time" && r["tid"] == tid)
        .unwrap();
    let observed = |r: &&Value| r["worker"] == worker["worker"] && r["target"] == worker["target"];
    let samples = rows
        .iter()
        .filter(observed)
        .filter(|r| r["name"] == "task_clock")
        .collect::<Vec<_>>();
    assert!(!samples.is_empty(), "{}", result["sources"][2]);
    for sample in samples {
        assert_eq!(
            sample["stack"].as_array().unwrap().last().unwrap()["address"],
            sample["ip"]
        );
        assert_eq!(sample["requested_period_ns"], 3_000_000);
        assert_eq!(sample["clock"], "CLOCK_MONOTONIC");
    }
    assert!(
        rows.iter()
            .filter(observed)
            .any(|r| r["off_cpu_ns"].as_u64().is_some_and(|n| n >= 5_000_000))
    );
    assert!(
        rows.iter()
            .filter(observed)
            .any(|r| r["scheduled_ns"].as_u64().is_some_and(|n| n > 0))
    );
}

#[test]
fn hardware_event_selection_reports_each_kernel_decision() {
    let events = [
        "instructions",
        "stalled_cycles_backend",
        "l1d_read_misses",
        "itlb_read_misses",
    ];
    let mut plan = json!({"pid":std::process::id(),"duration_ms":100,"interval_ms":15,
        "sources":["process",{"id":"hardware","optional":true}],"linux_events":events});
    let offer = preview(&plan).unwrap();
    let requested = &offer["sources"][1]["events"];
    assert_eq!(requested.as_array().unwrap().len(), events.len());
    let mut rows = Vec::new();
    let result = record(
        &plan,
        &offer,
        &mut |_, row| {
            rows.push(row);
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    assert!(rows.iter().any(|r| r["name"] == "cpu_time"));
    for (i, event) in events.iter().enumerate() {
        assert_eq!(requested[i]["name"], *event);
        let item = rows
            .iter()
            .find(|r| r["name"] == *event || r["event"] == *event)
            .unwrap();
        assert_eq!(item["event_type"], requested[i]["event_type"]);
        assert_eq!(item["selector"], requested[i]["selector"]);
        if item["name"] == "counter_unavailable" {
            assert!(item["reason"].is_string());
            assert!(item["value"].is_null());
            assert_eq!(result["sources"][1]["status"], "partial");
        } else {
            assert_eq!(item["scaled"], false);
            assert!(item["running_ns"].as_u64() <= item["enabled_ns"].as_u64());
        }
    }
    eprintln!("hardware outcome: {}", result["sources"][1]);
    plan["sources"] = json!(["process"]);
    assert!(preview(&plan).is_err());
}
