use super::*;
use anyhow::{Context, bail};
pub(crate) mod cgroup;
pub(crate) mod images;
pub(crate) mod perf;
use std::{fs, os::unix::fs::MetadataExt};

pub const RESIDENT: &str = "linux.proc.stat.rss_pages (approximate)";
fn stat(pid: u32) -> Result<Vec<u64>> {
    stat_path(std::path::Path::new(&format!("/proc/{pid}/stat")))
}
fn stat_path(path: &std::path::Path) -> Result<Vec<u64>> {
    let bytes = fs::read(path)?;
    // comm is arbitrary bytes and can contain a closing parenthesis.
    let fields = bytes
        .rsplitn(2, |&c| c == b')')
        .next()
        .context("missing proc fields")?;
    let parts: Vec<_> = std::str::from_utf8(fields)?
        .split_ascii_whitespace()
        .collect();
    ensure!(parts.len() > 21, "invalid process stat");
    if parts[0] == "Z" {
        return Err(std::io::Error::from_raw_os_error(libc::ESRCH).into());
    }
    [1, 7, 9, 11, 12, 17, 19, 20, 21]
        .into_iter()
        .map(|i| Ok(parts[i].parse()?))
        .collect()
}
pub fn sample(pid: u32) -> Result<Sample> {
    let a = stat(pid)?;
    let path = format!("/proc/{pid}");
    let image = fs::read_link(format!("{path}/exe"))?
        .to_string_lossy()
        .into_owned();
    let namespace = fs::read_link("/proc/self/ns/pid")?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let status = fs::read_to_string(format!("{path}/status")).ok();
    let status: Vec<_> = status
        .as_deref()
        .unwrap_or("")
        .lines()
        .filter(|line| {
            [
                "NSpid:",
                "Cpus_allowed_list:",
                "VmSwap:",
                "VmHWM:",
                "voluntary_ctxt_switches:",
                "nonvoluntary_ctxt_switches:",
            ]
            .iter()
            .any(|k| line.starts_with(k))
        })
        .collect();
    let io = fs::read_to_string(format!("{path}/io")).ok();
    let io_fields = io.as_deref().map(|text| {
        text.lines()
            .filter_map(|line| {
                let (name, value) = line.split_once(':')?;
                let count = value.trim().parse::<u64>().ok()?;
                Some((name.to_owned(), json!(count)))
            })
            .collect::<serde_json::Map<_, _>>()
    });
    let scheduler=fs::read_to_string(format!("{path}/schedstat")).ok().and_then(|line| {
        let mut values=line.split_whitespace().map(|v|v.parse::<u64>().ok());
        Some(json!({"runtime_ns":values.next()??,"runqueue_wait_ns":values.next()??,"timeslices":values.next()??,"scope":"thread group leader","accounting_enabled":"unknown"}))
    });
    let image_id = fs::metadata(format!("{path}/exe"))
        .ok()
        .map(|m| format!("{}:{}", m.dev(), m.ino()));
    let b = stat(pid)?;
    ensure!(a[6] == b[6], "process changed during acquisition");
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    ensure!(hz > 0 && page > 0, "unavailable system counter scale");
    let ns = |ticks: u64| (ticks as u128 * 1_000_000_000 / hz as u128) as u64;
    Ok(Sample {
        instance: Instance {
            pid,
            parent: b[0] as u32,
            image,
            image_id,
            lifetime: format!("{}:{}:{}", boot.trim(), namespace.display(), b[6]),
        },
        user_ns: ns(b[3]),
        kernel_ns: ns(b[4]),
        resident: b[8] * page as u64,
        native: json!({"provider":"procfs","ticks_per_second":hz,"user_ticks":b[3],"system_ticks":b[4],"page_size":page,"minor_faults":b[1],"major_faults":b[2],"threads":b[5],"vsize":b[7],"status":status,"io":io,"io_fields":io_fields,"leader_scheduler":scheduler}),
    })
}
pub fn parents() -> Result<Vec<(u32, u32)>> {
    Ok(fs::read_dir("/proc")?
        .filter_map(|entry| {
            let pid = entry.ok()?.file_name().to_str()?.parse().ok()?;
            Some((pid, stat(pid).ok()?[0] as u32))
        })
        .collect())
}

pub fn threads(pid: u32) -> Result<Vec<Value>> {
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    ensure!(hz > 0, "unavailable system counter scale");
    let ns = |ticks: u64| (ticks as u128 * 1_000_000_000 / hz as u128) as u64;
    let mut rows = vec![];
    for entry in fs::read_dir(format!("/proc/{pid}/task"))? {
        let entry = entry?;
        let tid: u32 = entry
            .file_name()
            .to_str()
            .context("invalid thread identity")?
            .parse()?;
        ensure!(rows.len() < 4096, "thread limit exceeded");
        match stat_path(&entry.path().join("stat")){
            Ok(s)=>rows.push(json!({"kind":"metric","name":"thread_cpu_time","value":ns(s[3])+ns(s[4]),"unit":"ns","quantity":"cumulative","user_ns":ns(s[3]),"kernel_ns":ns(s[4]),
                "worker":format!("{tid}:{}",s[6]),"tid":tid,"start_ticks":s[6],"user_ticks":s[3],"system_ticks":s[4],"ticks_per_second":hz})),
            Err(e)=>rows.push(json!({"kind":"event","name":"thread_unavailable","tid":tid,"reason":e.to_string()}))
        }
    }
    Ok(rows)
}

pub(super) fn native_units() -> Value {
    json!({"native.minor_faults":"count","native.major_faults":"count","native.vsize":"bytes",
        "native.io_fields.read_bytes":"bytes","native.io_fields.write_bytes":"bytes","native.io_fields.cancelled_write_bytes":"bytes",
        "native.io_fields.rchar":"bytes","native.io_fields.wchar":"bytes","native.io_fields.syscr":"count","native.io_fields.syscw":"count",
        "native.leader_scheduler.runqueue_wait_ns":"ns","native.leader_scheduler.runtime_ns":"ns","native.leader_scheduler.timeslices":"count"})
}
