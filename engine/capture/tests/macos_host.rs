#![cfg(target_os = "macos")]

use hunin_capture::{preview, record};
use serde_json::json;
use std::{
    sync::{
        Barrier,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

fn thread_clock() -> u64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) },
        0
    );
    (t.tv_sec * 1_000_000_000 + t.tv_nsec) as u64
}

#[test]
fn busy_and_parked_siblings_have_distinct_thread_process_and_host_readings() {
    for busy in 1..=2 {
        let gate = &Barrier::new(busy + 2);
        let stop = &AtomicBool::new(false);
        let plan = json!({"pid":std::process::id(),"sources":["process","macos.host","threads"],"duration_ms":350,"interval_ms":45});
        let offer = preview(&plan).unwrap();
        let mut rows = vec![];
        let measured = thread::scope(|scope| {
            let workers = (0..=busy)
                .map(|i| {
                    thread::Builder::new()
                        .name(format!("peer{i}"))
                        .spawn_scoped(scope, move || {
                            let start = thread_clock();
                            gate.wait();
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
                                if i == 0 {
                                    thread::park_timeout(Duration::from_secs(1));
                                } else {
                                    std::hint::spin_loop();
                                }
                            }
                            thread_clock() - start
                        })
                        .unwrap()
                })
                .collect::<Vec<_>>();
            gate.wait();
            let outcome = record(
                &plan,
                &offer,
                &mut |_, row| {
                    rows.push(row);
                    Ok(())
                },
                &mut || Ok(None),
            );
            stop.store(true, Ordering::Release);
            workers[0].thread().unpark();
            outcome.unwrap();
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        let cpu = rows
            .iter()
            .filter(|r| r["name"] == "cpu_time")
            .collect::<Vec<_>>();
        // Restrict thread comparisons to samples entirely bracketed by process reads.
        let start = cpu[0]["time_ns"].as_u64().unwrap();
        let end = cpu.last().unwrap()["read_start_ns"].as_u64().unwrap();
        eprintln!(
            "cpu_samples={} rows={} sample_bounds={}..{}ns",
            cpu.len(),
            rows.len(),
            start,
            end
        );
        let mut sum = 0;
        for (i, reference) in measured.iter().enumerate() {
            let name = format!("peer{i}");
            let times = rows
                .iter()
                .filter(|r| {
                    r["thread_name"] == name
                        && r["read_start_ns"].as_u64().unwrap() >= start
                        && r["time_ns"].as_u64().unwrap() <= end
                })
                .collect::<Vec<_>>();
            assert!(times.len() > 1, "{name}: {times:?}");
            let first = times[0];
            let last = times.last().unwrap();
            assert_eq!(first["units"]["user_ns"], "ns");
            assert_eq!(first["units"]["kernel_ns"], "ns");
            assert_eq!(first["handle"], last["handle"]);
            let delta = last["value"].as_u64().unwrap() - first["value"].as_u64().unwrap();
            eprintln!("{name} observed CPU {delta} ns within independent clock {reference} ns");
            assert!(delta <= reference + 1_000_000);
            if i == 0 {
                assert!(delta < 5_000_000)
            } else {
                assert!(delta > 0)
            }
            sum += delta;
        }
        let process =
            cpu.last().unwrap()["value"].as_u64().unwrap() - cpu[0]["value"].as_u64().unwrap();
        assert!(process + 1_000_000 >= sum);
        let hosts = rows
            .iter()
            .filter(|r| r["name"] == "host_cpu")
            .collect::<Vec<_>>();
        assert!(hosts.len() > 1);
        let power = rows
            .iter()
            .filter(|r| r["name"] == "host_power")
            .collect::<Vec<_>>();
        assert_eq!(power.len(), hosts.len());
        for row in power {
            assert_eq!(row["target"], hosts[0]["target"]);
            assert_eq!(row["scope"], "system");
            assert!(row["thermal_state_raw"].is_i64());
            assert_eq!(row["provider"], "NSProcessInfo");
            assert!(row["low_power_mode"].is_boolean() || row["low_power_mode"].is_null());
        }
        for host in hosts {
            assert_eq!(host["scope"], "system");
            assert_eq!(host["target"], host["host_id"]);
            assert_ne!(host["target"], cpu[0]["target"]);
            assert!(host.get("pid").is_none());
            let cores = host["processors"].as_object().unwrap();
            assert!(!cores.is_empty());
            assert_eq!(host["units"]["processors"]["cpu0"]["idle"], "ticks");
            for mode in ["user", "system", "idle", "nice"] {
                let per_cpu = cores.values().fold(0u32, |sum, t| {
                    sum.wrapping_add(t[mode].as_u64().unwrap() as u32)
                });
                let total = host["ticks"][mode].as_u64().unwrap() as u32;
                // Two independent Mach flavors can be read on either side of a tick.
                let difference = total.wrapping_sub(per_cpu).min(per_cpu.wrapping_sub(total));
                assert!(
                    difference <= 50 * cores.len() as u32,
                    "{mode}: {per_cpu} vs {total}"
                );
            }
        }
    }
}
