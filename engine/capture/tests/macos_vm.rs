#![cfg(target_os = "macos")]

use hunin_capture::{preview, record};
use serde_json::json;
use std::{fs, os::fd::AsRawFd, process::Command};

/// Observe the process while it is blocked at each checkpoint. The
/// independent Mach reads come from the workload, never the recorder.
#[test]
fn reserve_touch_share_and_release_match_task_info() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let exe = path.join("probe");
    assert!(
        Command::new("cc")
            .args(["-Wall", "-Werror", "tests/fixtures/macos_vm.c", "-o"])
            .arg(&exe)
            .status()
            .unwrap()
            .success()
    );
    let file = fs::File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(path.join("shared"))
        .unwrap();
    const MIB: u64 = 1 << 20;
    let size = 8 * MIB as usize;
    file.set_len(size as u64).unwrap();
    let shared = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    assert_ne!(shared, libc::MAP_FAILED);
    let plan = json!({"mode":"launch","cwd":path,"argv":[exe],"sources":["macos.vm"],"interval_ms":30,"duration_ms":5000,"checks":{"exit_code":0}});
    let mut phase = 0usize;
    let mut ready = false;
    let mut current = Vec::new();
    let mut snapshots = vec![];
    let result = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |source, row| {
            assert_eq!(source, "macos.vm");
            assert_ne!(row["name"], "vm_incomplete", "{}", row["reason"]);
            if row["scope"] == "system" {
                assert!(row.get("pid").is_none());
                assert_eq!(row["target"], row["host_id"]);
            } else {
                assert!(row["pid"].is_u64());
            }
            let last = row["name"] == "host_vm";
            current.push(row);
            if last {
                if ready {
                    snapshots.push(std::mem::take(&mut current));
                    fs::write(path.join(format!("next{phase}")), b"ok")?;
                    phase += 1;
                    ready = false;
                } else {
                    ready = path.join(format!("stage{phase}")).is_file();
                    current.clear();
                }
            }
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    let shared_byte = unsafe { shared.cast::<u8>().read_volatile() };
    assert_eq!(unsafe { libc::munmap(shared, size) }, 0);
    assert_eq!(result["execution"]["exit_code"], 0, "{result}");
    assert_eq!(shared_byte, 2);
    assert_eq!(snapshots.len(), 4);
    let row = |i: usize, name: &str| snapshots[i].iter().find(|r| r["name"] == name).unwrap();
    let get = |i, name: &str| row(i, name)["value"].as_u64().unwrap();
    for i in 0..4 {
        let check = fs::read_to_string(path.join(format!("stage{i}"))).unwrap();
        let mach = check
            .split_whitespace()
            .map(|n| n.parse::<u64>().unwrap())
            .collect::<Vec<_>>();
        for (k, key) in [
            "virtual_memory",
            "resident_memory",
            "physical_footprint",
            "lifetime_peak_footprint",
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(row(i, key)["unit"], "bytes");
            assert_eq!(row(i, key)["quantity"], "gauge");
            assert!(
                get(i, key).abs_diff(mach[k]) < MIB,
                "{i} {key}: {} vs {}",
                get(i, key),
                mach[k]
            );
        }
        assert!(get(i, "page_faults").abs_diff(mach[4]) < 64);
        assert_eq!(row(i, "page_faults")["quantity"], "cumulative");
        let host = row(i, "host_vm");
        assert_eq!(host["page_size"], mach[5]);
        assert!(host["physical_memory"].as_u64().unwrap() > 0);
        assert_eq!(host["units"]["swap_used"], "bytes");
        assert_eq!(host["units"]["active_pages"], "pages");
        if i == 2 {
            let mappings = row(i, "vm_regions")["regions"].as_array().unwrap();
            let find = |addr: u64| {
                mappings
                    .iter()
                    .find(|r| {
                        let base = r["address"].as_u64().unwrap();
                        base <= addr && addr < base + r["size_bytes"].as_u64().unwrap()
                    })
                    .unwrap()
            };
            let private = find(mach[6]);
            let shared = find(mach[7]);
            assert!(private["private_resident_pages"].as_u64().unwrap() * mach[5] >= 15 * MIB);
            assert!(
                shared["shared_resident_pages"].as_u64().unwrap() > 0,
                "{shared}"
            );
        }
    }
    assert!(get(1, "virtual_memory") >= get(0, "virtual_memory") + 63 * MIB);
    assert!(get(1, "resident_memory") < get(0, "resident_memory") + MIB);
    assert!(get(2, "physical_footprint") >= get(1, "physical_footprint") + 15 * MIB);
    assert!(get(3, "physical_footprint") + 15 * MIB <= get(2, "physical_footprint"));
    assert!(get(3, "lifetime_peak_footprint") >= get(2, "physical_footprint"));
    assert!(get(3, "virtual_memory") < get(1, "virtual_memory"));
}

#[test]
fn attach_can_join_vm_snapshots_without_relaunching() {
    let pid = std::process::id();
    let plan =
        json!({"mode":"attach","pid":pid,"duration_ms":500,"interval_ms":40,"sources":["process"]});
    let delivered = std::cell::Cell::new(false);
    let mut first = true;
    let mut seen = false;
    record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |id, row| {
            if id == "process" {
                delivered.set(true);
            }
            if id == "@control" {
                assert_eq!(row["status"], "applied", "{row}");
            }
            if id == "macos.vm" && row["name"] == "virtual_memory" {
                assert_eq!(row["source_generation"], "late");
                assert_eq!(row["pid"], pid);
                seen = true;
            }
            Ok(())
        },
        &mut || {
            Ok((delivered.get() && std::mem::take(&mut first)).then(|| {
                json!({"action":"add_source","id":"late","source":"macos.vm"}).to_string()
            }))
        },
    )
    .unwrap();
    assert!(seen);
}
