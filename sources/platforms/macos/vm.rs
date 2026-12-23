use super::*;

/// The process binding brackets all reads. VM counters and resident gauges
/// reflect adjacent kernel snapshots within the acquisition window.
pub(crate) fn rows(root: &Instance) -> Result<Vec<Value>> {
    let current = sample(root.pid)?;
    root.verify(&current.instance)?;
    let mut task: libc::proc_taskinfo = unsafe { mem::zeroed() };
    let size = mem::size_of_val(&task) as i32;
    // PROC_PIDTASKINFO writes a fixed-size proc_taskinfo, never target bytes.
    let n = unsafe {
        libc::proc_pidinfo(
            root.pid as i32,
            libc::PROC_PIDTASKINFO,
            0,
            std::ptr::from_mut(&mut task).cast(),
            size,
        )
    };
    ensure!(
        n == size,
        "task accounting unavailable: {}",
        io::Error::last_os_error()
    );
    let mut rows = vec![
        json!({"kind":"metric","scope":"process","name":"virtual_memory","unit":"bytes","quantity":"gauge","value":task.pti_virtual_size,"provider":"PROC_PIDTASKINFO"}),
        json!({"kind":"metric","scope":"process","name":"resident_memory","unit":"bytes","quantity":"gauge","value":task.pti_resident_size,"provider":"PROC_PIDTASKINFO"}),
        json!({"kind":"metric","scope":"process","name":"physical_footprint","unit":"bytes","quantity":"gauge","value":current.native["phys_footprint"],"provider":"proc_pid_rusage.v4"}),
        json!({"kind":"metric","scope":"process","name":"lifetime_peak_footprint","unit":"bytes","quantity":"gauge","value":current.native["lifetime_max_phys_footprint"],"provider":"proc_pid_rusage.v4","window":"process lifetime through this read"}),
    ];
    for (name, raw) in [
        ("page_faults", task.pti_faults),
        ("cow_faults", task.pti_cow_faults),
        ("pageins", task.pti_pageins),
    ] {
        rows.push(json!({"kind":"metric","scope":"process","name":name,"unit":"count","quantity":"cumulative",
            "value":raw as u32,"native_signed":raw,"provider":"PROC_PIDTASKINFO","counter_width":32,"wraps":"unknown"}));
    }
    rows.push(regions(root.pid, 1024));
    for row in &mut rows {
        row["image"] = json!(current.instance.image);
        row["image_id"] = json!(current.instance.image_id);
    }
    rows.push(host()?);
    let after = sample(root.pid)?;
    current.instance.verify(&after.instance)?;
    ensure!(
        current.instance.image_id == after.instance.image_id
            && current.instance.image == after.instance.image,
        "image changed during VM snapshot"
    );
    Ok(rows)
}

// sys/proc_info.h exposes the fixed PROC_PIDREGIONINFO record but libc
// does not bind it. Never request the path, read any mapping or acquire a
// task port. Page counts belong to a mapping and may describe alias pages.
#[repr(C)]
#[derive(Default)]
struct Region {
    protection: u32,
    max_protection: u32,
    inheritance: u32,
    flags: u32,
    offset: u64,
    behavior: u32,
    user_wired_count: u32,
    tag: u32,
    resident: u32,
    shared_now_private: u32,
    swapped: u32,
    dirtied: u32,
    ref_count: u32,
    shadow_depth: u32,
    share_mode: u32,
    private_resident: u32,
    shared_resident: u32,
    object: u32,
    depth: u32,
    address: u64,
    size: u64,
}
const _: () = assert!(mem::size_of::<Region>() == 96);

fn region(pid: u32, cursor: u64) -> Result<Option<Region>> {
    const PROC_PIDREGIONINFO: i32 = 7;
    let mut region = Region::default();
    let size = mem::size_of_val(&region) as i32;
    // The kernel bounds the copy by the buffer length and reports its size.
    let n = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            PROC_PIDREGIONINFO,
            cursor,
            std::ptr::from_mut(&mut region).cast(),
            size,
        )
    };
    if n == size {
        return Ok(Some(region));
    }
    let error = io::Error::last_os_error();
    // Darwin returns EINVAL when there is no region at or beyond the cursor.
    if n == 0 && cursor > 0 && error.raw_os_error() == Some(libc::EINVAL) {
        return Ok(None);
    }
    anyhow::bail!("region read returned {n} bytes: {error}")
}

fn regions(pid: u32, limit: usize) -> Value {
    let mut mappings = Vec::new();
    let mut cursor = 0;
    let mut mapped = 0_u64;
    let reason = loop {
        let entry = match region(pid, cursor) {
            Ok(None) => break None,
            Ok(Some(r)) => r,
            Err(error) => break Some(error.to_string()),
        };
        if mappings.len() == limit {
            break Some("region limit exceeded".to_owned());
        }
        let Some(next) = entry
            .address
            .checked_add(entry.size)
            .filter(|_| entry.address >= cursor && entry.size != 0)
        else {
            break Some("mapping changed during enumeration".to_owned());
        };
        cursor = next;
        mapped += entry.size; // disjoint, monotonically increasing virtual ranges
        mappings.push(json!({
            "address":entry.address,"size_bytes":entry.size,"offset_bytes":entry.offset,
            "protection":entry.protection,"flags":entry.flags,"share_mode":entry.share_mode,
            "object_id":entry.object,"tag":entry.tag,"resident_pages":entry.resident,
            "private_resident_pages":entry.private_resident,"shared_resident_pages":entry.shared_resident,
            "shared_now_private_pages":entry.shared_now_private,"swapped_out_pages":entry.swapped,
            "dirtied_pages":entry.dirtied
        }));
    };
    let complete = reason.is_none();
    json!({"kind":"event","scope":"process","provider":"PROC_PIDREGIONINFO",
        "name":if complete {"vm_regions"} else {"vm_incomplete"},"reason":reason,"complete":complete,
        "quantity":"gauge","observed_mapped_bytes":mapped,"region_count":mappings.len(),"limit":limit,
        "units":{"observed_mapped_bytes":"bytes","region_count":"regions"},
        "meaning":"non-atomic virtual ranges. page counts may alias. object ids are snapshot hints only",
        "unavailable":"process commit charge and process memory limits are not reported by these APIs",
        "regions":mappings})
}

#[allow(deprecated)]
fn statistics() -> Result<libc::vm_statistics64> {
    let mut data: libc::vm_statistics64 = unsafe { mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // host_statistics64 can return an earlier revision than the SDK. Only
    // use the common fields through rev1. Release our send right on failure too.
    let rc = with_host(|port| unsafe {
        Ok(libc::host_statistics64(
            port,
            libc::HOST_VM_INFO64,
            std::ptr::from_mut(&mut data).cast(),
            &mut count,
        ))
    })?;
    ensure!(
        rc == 0
            && count as usize * mem::size_of::<libc::integer_t>()
                >= mem::offset_of!(libc::vm_statistics64, swapped_count),
        "VM statistics unavailable ({rc}, {count} words)"
    );
    Ok(data)
}

fn host() -> Result<Value> {
    let mut row = json!({"kind":"event","scope":"system","name":"host_vm",
        "host_id":format!("macos:boot:{}",boot()?),
        "provider":"HOST_VM_INFO64 and sysctl","quantity":"gauge",
        "meaning":"system-wide including unrelated processes. free pages include speculative pages"});
    let mut failures = vec![];
    // The sysctls below return uint64_t, int32_t and struct xsw_usage
    // respectively. Missing values stay absent and carry an acquisition error.
    for (key, result, unit) in [
        (
            "page_size",
            unsafe { sysctl::<u64>(c"hw.pagesize") },
            "bytes",
        ),
        (
            "physical_memory",
            unsafe { sysctl::<u64>(c"hw.memsize") },
            "bytes",
        ),
        (
            "pressure_level_raw",
            unsafe { sysctl::<u32>(c"kern.memorystatus_vm_pressure_level") }.map(u64::from),
            "level",
        ),
    ] {
        match result {
            Ok(n) => {
                row[key] = json!(n);
                row["units"][key] = json!(unit);
            }
            Err(e) => failures.push(format!("{key}: {e}")),
        }
    }
    match unsafe { sysctl::<libc::xsw_usage>(c"vm.swapusage") } {
        Ok(swap) => {
            for (key, n) in [
                ("swap_total", swap.xsu_total),
                ("swap_available", swap.xsu_avail),
                ("swap_used", swap.xsu_used),
                ("swap_page_size", u64::from(swap.xsu_pagesize)),
            ] {
                row[key] = json!(n);
                row["units"][key] = json!("bytes");
            }
        }
        Err(e) => failures.push(format!("vm.swapusage: {e}")),
    }
    match statistics() {
        Ok(s) => {
            for (key, n) in [
                ("free_pages", s.free_count),
                ("active_pages", s.active_count),
                ("inactive_pages", s.inactive_count),
                ("wired_pages", s.wire_count),
                ("compressor_pages", s.compressor_page_count),
                ("file_backed_pages", s.external_page_count),
                ("anonymous_pages", s.internal_page_count),
                ("purgeable_pages", s.purgeable_count),
            ] {
                row[key] = json!(n);
                row["units"][key] = json!("pages");
            }
        }
        Err(e) => failures.push(e.to_string()),
    }
    if !failures.is_empty() {
        row["name"] = json!("vm_incomplete");
        row["reason"] = json!(failures.join(", "));
    }
    Ok(row)
}

#[test]
fn region_budget_retains_a_prefix_without_claiming_a_complete_map() {
    let row = regions(std::process::id(), 1);
    assert_eq!(row["name"], "vm_incomplete");
    assert_eq!(row["complete"], false);
    assert_eq!(row["region_count"], 1);
    assert_eq!(
        row["observed_mapped_bytes"],
        row["regions"][0]["size_bytes"]
    );
    assert_eq!(row["reason"], "region limit exceeded");
}

/// Passive executable region inventory for an explicitly selected PID. This
/// reads file names through libproc, never memory or a task port.
pub(crate) fn executable_regions(pid: u32) -> Result<Value> {
    let mut mappings = Vec::new();
    let mut cursor = 0;
    let mut missing = 0;
    let mut finished = false;
    for _ in 0..8192 {
        let Some(entry) = region(pid, cursor)? else {
            finished = true;
            break;
        };
        cursor = entry
            .address
            .checked_add(entry.size)
            .filter(|_| entry.address >= cursor && entry.size != 0)
            .ok_or_else(|| anyhow::anyhow!("mapping changed during enumeration"))?;
        if entry.protection & libc::VM_PROT_EXECUTE as u32 == 0 {
            continue;
        }
        if mappings.len() == 512 {
            break;
        }
        let mut bytes = [0_u8; libc::PATH_MAX as usize];
        // libproc writes at most the supplied byte count and returns the path length.
        let n = unsafe {
            libc::proc_regionfilename(
                pid as i32,
                entry.address,
                bytes.as_mut_ptr().cast(),
                bytes.len() as u32,
            )
        };
        let path = if n > 0 && (n as usize) < bytes.len() {
            std::str::from_utf8(&bytes[..n as usize])
                .ok()
                .map(|s| s.trim_end_matches('\0'))
        } else {
            None
        };
        missing += usize::from(path.is_none());
        mappings.push(
            json!({"base":entry.address,"size":entry.size,"offset":entry.offset,"path":path}),
        );
    }
    Ok(
        json!({"provider":"libproc executable regions","entries":mappings,"truncated":!finished,
        "unknown_paths":missing, "scope":"region paths only. shared cache members and anonymous JIT code may be unresolved"}),
    )
}
