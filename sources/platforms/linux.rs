use super::*;
use anyhow::{Context, bail};
pub(crate) mod cgroup;
pub(crate) mod disk;
pub(crate) mod events;
pub(crate) mod host;
pub(crate) mod images;
pub(crate) mod io;
pub(crate) mod perf;
pub(crate) mod sockets;
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(crate) mod unwind;
use std::{fs, os::unix::fs::MetadataExt};

pub const RESIDENT: &str = "linux.proc.stat.rss_pages (approximate)";
struct Stat {
    state: char,
    parent: u32,
    minor_faults: u64,
    major_faults: u64,
    user: u64,
    kernel: u64,
    priority: i64,
    nice: i64,
    threads: u64,
    birth: u64,
    vsize: u64,
    rss: u64,
    cpu: u32,
    rt_priority: u32,
    policy: u32,
}

fn stat(pid: u32) -> Result<Stat> {
    read_stat(std::path::Path::new(&format!("/proc/{pid}/stat")), true)
}
fn stat_path(path: &std::path::Path) -> Result<Stat> {
    read_stat(path, false)
}
fn read_stat(path: &std::path::Path, group: bool) -> Result<Stat> {
    let bytes = fs::read(path)?;
    // comm is arbitrary bytes and can contain a closing parenthesis.
    let fields = bytes
        .rsplitn(2, |&c| c == b')')
        .next()
        .context("missing proc fields")?;
    let parts: Vec<_> = std::str::from_utf8(fields)?
        .split_ascii_whitespace()
        .collect();
    ensure!(parts.len() > 38, "invalid process stat");
    let threads = parts[17].parse()?;
    if parts[0] == "Z" && !(group && threads > 1) {
        return Err(std::io::Error::from_raw_os_error(libc::ESRCH).into());
    }
    // The first remaining token is field 3 of proc_pid_stat(5).
    Ok(Stat {
        state: parts[0].parse()?,
        parent: parts[1].parse()?,
        minor_faults: parts[7].parse()?,
        major_faults: parts[9].parse()?,
        user: parts[11].parse()?,
        kernel: parts[12].parse()?,
        priority: parts[15].parse()?,
        nice: parts[16].parse()?,
        threads,
        birth: parts[19].parse()?,
        vsize: parts[20].parse()?,
        rss: parts[21].parse()?,
        cpu: parts[36].parse()?,
        rt_priority: parts[37].parse()?,
        policy: parts[38].parse()?,
    })
}

fn schedstat(path: &std::path::Path, scope: &str) -> Option<Value> {
    let line = fs::read_to_string(path.join("schedstat")).ok()?;
    let mut values = line.split_whitespace().map(|v| v.parse::<u64>().ok());
    Some(
        json!({"runtime_ns":values.next()??,"runqueue_wait_ns":values.next()??,
        "timeslices":values.next()??,"scope":scope,"accounting_enabled":"unknown"}),
    )
}
// The initial thread can exit before other threads. In that case the
// thread group still accounts CPU ticks, but its leader no longer exposes
// the shared address space. Never use the leader's zero RSS as a reading.
fn address_space(pid: u32, group: &Stat) -> Result<(String, Option<String>, u64, u64, u32)> {
    fn image(path: &std::path::Path) -> Result<(String, Option<String>)> {
        let exe = path.join("exe");
        let name = fs::read_link(&exe)?.to_string_lossy().into_owned();
        let id = fs::metadata(&exe)
            .ok()
            .map(|m| format!("{}:{}", m.dev(), m.ino()));
        Ok((name, id))
    }
    let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
    if group.state != 'Z' && group.vsize != 0 {
        let (name, id) = image(&proc)?;
        return Ok((name, id, group.vsize, group.rss, pid));
    }
    for entry in fs::read_dir(proc.join("task"))?.take(4096) {
        let entry = entry?;
        let tid: u32 = entry.file_name().to_string_lossy().parse()?;
        if tid == pid {
            continue;
        }
        let task = entry.path();
        let info = task.join("stat");
        let Ok(before) = stat_path(&info) else {
            continue;
        };
        if before.vsize == 0 {
            continue;
        }
        let (name, id) = match image(&task) {
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                continue;
            }
            other => other?,
        };
        if let Ok(after) = stat_path(&info)
            && after.birth == before.birth
            && after.vsize != 0
        {
            return Ok((name, id, after.vsize, after.rss, tid));
        }
    }
    Err(std::io::Error::from_raw_os_error(libc::ESRCH).into())
}

pub fn sample(pid: u32) -> Result<Sample> {
    let a = stat(pid)?;
    let path = format!("/proc/{pid}");
    let (image, image_id, vsize, resident, address_space_tid) = address_space(pid, &a)?;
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
    let scheduler = schedstat(path.as_ref(), "thread group leader");
    let b = stat(pid)?;
    ensure!(a.birth == b.birth, "process changed during acquisition");
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    ensure!(hz > 0 && page > 0, "unavailable system counter scale");
    let ns = |ticks: u64| (ticks as u128 * 1_000_000_000 / hz as u128) as u64;
    Ok(Sample {
        instance: Instance {
            pid,
            parent: b.parent,
            image,
            image_id,
            lifetime: format!("{}:{}:{}", boot.trim(), namespace.display(), b.birth),
        },
        user_ns: ns(b.user),
        kernel_ns: ns(b.kernel),
        resident: resident
            .checked_mul(page as u64)
            .context("invalid resident size")?,
        native: json!({"provider":"procfs","ticks_per_second":hz,"user_ticks":b.user,"system_ticks":b.kernel,"page_size":page,"minor_faults":b.minor_faults,"major_faults":b.major_faults,"threads":b.threads,"vsize":vsize,"address_space_tid":address_space_tid,"leader_state":b.state,"status":status,"io":io,"io_fields":io_fields,"leader_scheduler":scheduler}),
    })
}
pub fn parents(expired: impl Fn() -> bool) -> Result<Vec<(u32, u32)>> {
    Ok(fs::read_dir("/proc")?
        .take_while(|_| !expired())
        .filter_map(|entry| {
            let pid = entry.ok()?.file_name().to_str()?.parse().ok()?;
            Some((pid, stat(pid).ok()?.parent))
        })
        .collect())
}

fn thread_row(path: &std::path::Path, tid: u32, hz: libc::c_long) -> Result<Value> {
    let stat = path.join("stat");
    let birth = stat_path(&stat)?.birth;
    let scheduler = schedstat(path, "thread");
    let s = stat_path(&stat)?;
    ensure!(s.birth == birth, "thread changed during scheduler read");
    let ns = |ticks: u64| (ticks as u128 * 1_000_000_000 / hz as u128) as u64;
    Ok(
        json!({"kind":"metric","name":"thread_cpu_time","value":ns(s.user)+ns(s.kernel),"unit":"ns","quantity":"cumulative",
            "user_ns":ns(s.user),"kernel_ns":ns(s.kernel),"worker":format!("{tid}:{birth}"),"tid":tid,"start_ticks":birth,
            "user_ticks":s.user,"system_ticks":s.kernel,"ticks_per_second":hz,"state":s.state,
            "last_cpu":s.cpu,"priority":s.priority,"nice":s.nice,"rt_priority":s.rt_priority,"policy":s.policy,
            "scheduler":scheduler,"units":{"scheduler.runqueue_wait_ns":"ns","scheduler.runtime_ns":"ns","scheduler.timeslices":"count"}
        }),
    )
}

pub fn threads(pid: u32) -> Result<Vec<Value>> {
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    ensure!(hz > 0, "unavailable system counter scale");
    let mut rows = vec![];
    for entry in fs::read_dir(format!("/proc/{pid}/task"))? {
        let entry = entry?;
        let tid: u32 = entry
            .file_name()
            .to_str()
            .context("invalid thread identity")?
            .parse()?;
        ensure!(rows.len() < 4096, "thread limit exceeded");
        match thread_row(&entry.path(),tid,hz) {
            Ok(row)=>rows.push(row),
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

pub(crate) mod vm;
