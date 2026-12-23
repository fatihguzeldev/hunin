// PROCESS_QUERY_INFORMATION permits VirtualQueryEx. Do not request
// PROCESS_VM_READ or open a mapped file to interpret its pages.
use super::*;
use std::io;
use windows_sys::Win32::{
    Foundation::ERROR_INVALID_PARAMETER,
    System::{
        Memory::{
            MEM_COMMIT, MEM_FREE, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEM_RESERVE,
            MEMORY_BASIC_INFORMATION, VirtualQueryEx,
        },
        ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS_EX2},
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::{GetCurrentProcess, PROCESS_QUERY_INFORMATION},
    },
};

pub(crate) fn rows(root: &Instance) -> Result<Vec<Value>> {
    let before = sample(root.pid)?;
    root.verify(&before.instance)?;
    let mut rows = vec![
        json!({"kind":"event","name":"virtual_memory","scope":"process",
        "provider":"GetProcessMemoryInfo","quantity":"gauge","working_set":before.resident,
        "private_commit":before.native["PrivateUsage"],"units":{"working_set":"bytes","private_commit":"bytes"},
        "limits":before.native["limits"],"job":before.native["job"],
        "meaning":"commit charge does not establish bytes in swap. shared pages may appear in several working sets"}),
        json!({"kind":"event","name":"memory_peaks","scope":"process","quantity":"peak",
            "window":"process lifetime","provider":"GetProcessMemoryInfo",
            "working_set":before.native["PeakWorkingSetSize"],"private_commit":before.native["PeakPagefileUsage"],
            "units":{"working_set":"bytes","private_commit":"bytes"}}),
        json!({"kind":"metric","name":"page_faults","scope":"process","quantity":"cumulative",
            "provider":"GetProcessMemoryInfo","value":before.native["PageFaultCount"],"unit":"count",
            "reported_width":32,"overflow":"may wrap","window":"process lifetime"}),
    ];
    match query(root) {
        Ok(handle) => {
            // Older systems can reject EX2 or only fill the common prefix.
            let mut info = PROCESS_MEMORY_COUNTERS_EX2 {
                cb:mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
                PrivateWorkingSetSize:usize::MAX, SharedCommitUsage:u64::MAX,
                ..Default::default()
            };
            let ok = unsafe { GetProcessMemoryInfo(handle.0, std::ptr::from_mut(&mut info).cast(), info.cb) };
            if ok == 0 {
                rows[0]["ex2"] = unavailable();
            } else if info.PrivateWorkingSetSize == usize::MAX || info.SharedCommitUsage == u64::MAX {
                rows[0]["ex2"] = json!({"unavailable":"extended fields not supplied"});
            } else {
                rows[0]["private_working_set"] = json!(info.PrivateWorkingSetSize);
                rows[0]["shared_commit"] = json!(info.SharedCommitUsage);
                rows[0]["units"]["private_working_set"] = json!("bytes");
                rows[0]["units"]["shared_commit"] = json!("bytes");
                rows[0]["ex2"] = json!("PROCESS_MEMORY_COUNTERS_EX2, separate read");
            }
            rows.push(regions(handle.0, 2048));
            ensure_live(handle.0)?;
        }
        Err(error) => rows.push(json!({"kind":"event","scope":"process","name":"vm_incomplete",
            "provider":"VirtualQueryEx and PROCESS_MEMORY_COUNTERS_EX2","reason":error.to_string()})),
    }
    rows.push(host()?);
    root.verify(&sample(root.pid)?.instance)?;
    Ok(rows)
}

fn query(root: &Instance) -> Result<Handle> {
    let raw = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SYNCHRONIZE, 0, root.pid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    let handle = Handle(raw);
    ensure_live(handle.0)?;
    ensure!(
        format!("filetime:{}", times(handle.0)?.0) == root.lifetime,
        "VM process changed"
    );
    Ok(handle)
}

fn regions(handle: HANDLE, limit: usize) -> Value {
    let mut cursor = 0usize;
    let mut entries = Vec::new();
    let mut reserved = 0usize;
    let mut committed = 0usize;
    let mut mapped = 0usize;
    let reason = loop {
        let mut region = MEMORY_BASIC_INFORMATION::default();
        let size = mem::size_of_val(&region);
        let got = unsafe { VirtualQueryEx(handle, cursor as *const _, &mut region, size) };
        if got == 0 {
            let e = io::Error::last_os_error();
            if cursor != 0 && e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                break None;
            }
            break Some(e.to_string());
        }
        let address = region.BaseAddress as usize;
        let bytes = region.RegionSize;
        let Some(next) = address
            .checked_add(bytes)
            .filter(|_| got == size && address == cursor && bytes > 0)
        else {
            break Some("incomplete or overlapping VM region".to_owned());
        };
        cursor = next;
        if region.State == MEM_FREE {
            continue;
        }
        if entries.len() == limit {
            break Some("region limit exceeded".to_owned());
        }
        match region.State {
            MEM_COMMIT => committed += bytes,
            MEM_RESERVE => reserved += bytes,
            _ => break Some("unknown VM state".to_owned()),
        }
        if matches!(region.Type, MEM_IMAGE | MEM_MAPPED) {
            mapped += bytes;
        }
        entries.push(json!({"address":address,"allocation_base":region.AllocationBase as usize,
            "size_bytes":bytes,"state":region.State,"committed":region.State == MEM_COMMIT,
            "type":region.Type,"mapping":match region.Type { MEM_IMAGE=>"image",MEM_MAPPED=>"mapped",MEM_PRIVATE=>"private",_=>"unknown" },
            "protection":region.Protect,"allocation_protection":region.AllocationProtect}));
    };
    let complete = reason.is_none();
    json!({"kind":"event","name":if complete{"vm_regions"}else{"vm_incomplete"},"scope":"process",
        "provider":"VirtualQueryEx","quantity":"gauge","reason":reason,"complete":complete,
        "observed_virtual_bytes":committed+reserved,"observed_reserved_bytes":reserved,
        "observed_committed_bytes":committed,"observed_mapped_bytes":mapped,
        "units":{"observed_virtual_bytes":"bytes","observed_reserved_bytes":"bytes","observed_committed_bytes":"bytes","observed_mapped_bytes":"bytes"},
        "meaning":"non-atomic address ranges. mapped bytes include image views and can overlap committed and reserved totals. copy-on-write pages keep their mapping type",
        "region_count":entries.len(),"regions":entries,"limit":limit})
}

fn host() -> Result<Value> {
    // Bound the host identity to this collector lifetime. No boot identifier
    // or equality with system observations from another machine is assumed.
    let id = format!(
        "windows:observer:{}:{}",
        std::process::id(),
        times(unsafe { GetCurrentProcess() })?.0
    );
    let mut row = json!({"kind":"event","name":"host_vm","scope":"system","host_id":id,
        "provider":"GetPerformanceInfo and GlobalMemoryStatusEx","quantity":"gauge",
        "meaning":"visible host physical memory and commit in pages. commit_peak covers the time since boot",
        "peak_window":"system startup"});
    let mut failures = vec![];
    let mut p = PERFORMANCE_INFORMATION::default();
    if unsafe { GetPerformanceInfo(&mut p, mem::size_of::<PERFORMANCE_INFORMATION>() as u32) } == 0
    {
        failures.push(io::Error::last_os_error().to_string());
    } else {
        row["page_size"] = json!(p.PageSize);
        row["units"]["page_size"] = json!("bytes");
        for (key, value) in [
            ("commit_total", p.CommitTotal),
            ("commit_limit", p.CommitLimit),
            ("commit_peak", p.CommitPeak),
            ("physical_total", p.PhysicalTotal),
            ("physical_available", p.PhysicalAvailable),
            ("system_cache", p.SystemCache),
            ("kernel_total", p.KernelTotal),
            ("kernel_paged", p.KernelPaged),
            ("kernel_nonpaged", p.KernelNonpaged),
        ] {
            row[key] = json!(value);
            row["units"][key] = json!("pages");
        }
    }
    let mut status = MEMORYSTATUSEX {
        dwLength: mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        failures.push(io::Error::last_os_error().to_string());
    } else {
        row["physical_load"] = json!(status.dwMemoryLoad);
        row["units"]["physical_load"] = json!("percent");
    }
    if !failures.is_empty() {
        row["name"] = json!("vm_incomplete");
        row["reason"] = json!(failures.join(", "));
    }
    Ok(row)
}
