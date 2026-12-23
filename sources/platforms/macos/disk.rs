use super::*;

#[repr(C)]
#[derive(Default, Copy, Clone)]
struct Disk {
    registry_id: u64,
    values: [u64; 12],
    valid: u64,
}

pub(crate) fn rows(root: &Instance) -> Result<Vec<Value>> {
    unsafe extern "C" {
        fn hunin_disks(out: *mut Disk, capacity: usize, partial: *mut i32) -> usize;
    }
    root.verify(&sample(root.pid)?.instance)?;
    let host = format!("macos:boot:{}", boot()?);
    let mut disks = [Disk::default(); 128];
    let mut partial = 0;
    // The shim fills only the supplied slots, with one validity bit per
    // field, releasing the registry objects before returning.
    let n = unsafe { hunin_disks(disks.as_mut_ptr(), disks.len(), &mut partial) };
    ensure!(
        n > 0 && n <= disks.len(),
        "no visible block storage drivers"
    );
    let mut rows = Vec::new();
    for disk in &disks[..n] {
        if disk.registry_id == 0 || disk.valid == 0 {
            partial = 1;
            continue;
        }
        let mut row = json!({"kind":"event","name":"disk_counters","scope":"system",
            "host_id":host, "device":disk.registry_id,"registry_id":disk.registry_id,
            "provider":"IOBlockStorageDriver Statistics","quantity":"cumulative",
            "window":"since driver instantiation","wraps":"unknown",
            "definition":"block driver totals include unrelated activity. virtual devices may overlap. latency and total time are separate driver counters"});
        for (i, field) in [
            "read_bytes",
            "write_bytes",
            "reads",
            "writes",
            "read_errors",
            "write_errors",
            "read_retries",
            "write_retries",
            "read_total_ns",
            "write_total_ns",
            "read_latency_ns",
            "write_latency_ns",
        ]
        .iter()
        .enumerate()
        {
            if disk.valid & (1 << i) == 0 {
                partial = 1;
                continue;
            }
            row[*field] = json!(disk.values[i]);
            row["units"][*field] = json!(if field.ends_with("_ns") {
                "ns"
            } else if field.ends_with("_bytes") {
                "bytes"
            } else {
                "count"
            });
        }
        rows.push(row);
    }
    if partial != 0 {
        rows.push(json!({"kind":"event","name":"disk_incomplete","scope":"system","host_id":host,
            "reason":"driver changed, one or more counters unavailable, or 128 device limit reached"}));
    }
    root.verify(&sample(root.pid)?.instance)?;
    Ok(rows)
}
