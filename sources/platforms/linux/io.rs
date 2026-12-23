// A syscall observed twice can be a repeated operation. Preserve sampling
// scope, never infer a start, completion, cause or duration from snapshots.
use super::*;
use std::{io::Read, path::Path};

fn native_abi(pid: u32) -> bool {
    let mut header = [0u8; 20];
    if fs::File::open(format!("/proc/{pid}/exe"))
        .and_then(|mut f| f.read_exact(&mut header))
        .is_err()
        || !header.starts_with(b"\x7fELF\x02\x01")
    {
        return false;
    }
    match u16::from_le_bytes([header[18], header[19]]) {
        62 => cfg!(target_arch = "x86_64"),
        183 => cfg!(target_arch = "aarch64"),
        _ => false,
    }
}

fn syscall(path: &Path, native: bool) -> Result<Value> {
    let text = fs::read_to_string(path.join("syscall"))?;
    let mut parts = text.split_ascii_whitespace();
    let status = parts.next().context("missing syscall status")?;
    if status == "running" || status == "-1" {
        return Ok(json!({"status":if status=="-1" {"outside syscall"}else{"running"}}));
    }
    let number: libc::c_long = status.parse()?;
    if !native {
        return Ok(json!({"number":number,"unavailable":"cannot verify syscall ABI"}));
    }
    let (name, fd, bytes) = match number {
        libc::SYS_read => ("read", true, true),
        libc::SYS_write => ("write", true, true),
        libc::SYS_pread64 => ("pread64", true, true),
        libc::SYS_pwrite64 => ("pwrite64", true, true),
        libc::SYS_readv => ("readv", true, false),
        libc::SYS_writev => ("writev", true, false),
        libc::SYS_fsync => ("fsync", true, false),
        libc::SYS_fdatasync => ("fdatasync", true, false),
        libc::SYS_sendto => ("sendto", true, true),
        libc::SYS_recvfrom => ("recvfrom", true, true),
        libc::SYS_epoll_pwait => ("epoll_pwait", true, false),
        #[cfg(target_arch = "x86_64")]
        libc::SYS_epoll_wait => ("epoll_wait", true, false),
        libc::SYS_ppoll => ("ppoll", false, false),
        libc::SYS_nanosleep => ("nanosleep", false, false),
        libc::SYS_clock_nanosleep => ("clock_nanosleep", false, false),
        libc::SYS_futex => ("futex", false, false),
        _ => return Ok(json!({"number":number,"name":null})),
    };
    let mut result = json!({"number":number,"name":name});
    let parse = |s: &str| u64::from_str_radix(s.trim_start_matches("0x"), 16);
    if fd {
        let descriptor = parse(parts.next().context("missing syscall fd")?)?;
        result["fd"] = json!(u32::try_from(descriptor)?);
    }
    if bytes {
        result["requested_bytes"] = json!(parse(parts.nth(1).context("missing syscall length")?)?);
    }
    Ok(result)
}

fn descriptor(path: &Path, fd: u32) -> Result<Value> {
    let link = path.join("fd").join(fd.to_string());
    let target = fs::read_link(&link)?;
    let mut info = String::new();
    fs::File::open(path.join("fdinfo").join(fd.to_string()))?
        .take(4096)
        .read_to_string(&mut info)?;
    ensure!(fs::read_link(&link)? == target, "descriptor target changed");
    let field = |key| {
        info.lines()
            .find_map(|l| l.strip_prefix(key).map(str::trim))
    };
    let n = |key| field(key).and_then(|s| s.parse::<u64>().ok());
    Ok(
        json!({"fd":fd,"path":target.to_string_lossy(),"position":n("pos:"),"mount_id":n("mnt_id:"),
        "inode":n("ino:"),"flags":field("flags:").and_then(|s|u32::from_str_radix(s,8).ok())}),
    )
}

fn task(path: &Path, tid: u32, native: bool) -> Result<Value> {
    let stat = path.join("stat");
    let before = stat_path(&stat)?;
    let mut call = syscall(path, native).unwrap_or_else(|e| json!({"unavailable":e.to_string()}));
    let channel = fs::read_to_string(path.join("wchan"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| s != "0" && !s.is_empty());
    if let Some(fd) = call["fd"].as_u64() {
        let info =
            descriptor(path, fd as u32).unwrap_or_else(|e| json!({"unavailable":e.to_string()}));
        if syscall(path, native).is_ok_and(|later| later == call) {
            call["descriptor_at_read"] = info;
        } else {
            call["changed"] = json!(true);
        }
    }
    let counters = match fs::read_to_string(path.join("io")) {
        Ok(data) => Value::Object(
            data.lines()
                .filter_map(|line| {
                    let (key, n) = line.split_once(':')?;
                    Some((key.to_owned(), json!(n.trim().parse::<u64>().ok()?)))
                })
                .collect(),
        ),
        Err(e) => json!({"unavailable":e.to_string()}),
    };
    let scheduler = schedstat(path, "thread");
    let status = fs::read_to_string(path.join("status")).unwrap_or_default();
    let field = |key| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key).map(str::trim))
    };
    let switches = |key| field(key).and_then(|s| s.parse::<u64>().ok());
    let after = stat_path(&stat)?;
    ensure!(
        before.birth == after.birth,
        "thread replaced during I/O read"
    );
    Ok(
        json!({"kind":"event","name":"thread_io","scope":"thread","tid":tid,"worker":format!("{tid}:{}",after.birth),
        "state_before":before.state,"state_after":after.state,"cpu_before":before.cpu,"cpu_after":after.cpu,
        "wait_channel":channel,"syscall":call,"io":counters,"scheduler":scheduler,"allowed_cpus":field("Cpus_allowed_list:"),
        "voluntary_switches":switches("voluntary_ctxt_switches:"),"involuntary_switches":switches("nonvoluntary_ctxt_switches:"),
        "meaning":"sampled state and syscall. Counters are cumulative. Storage bytes can differ from syscall characters.",
        "units":{"io.read_bytes":"bytes","io.write_bytes":"bytes","io.cancelled_write_bytes":"bytes",
            "io.rchar":"bytes","io.wchar":"bytes","io.syscr":"count","io.syscw":"count",
            "scheduler.runtime_ns":"ns","scheduler.runqueue_wait_ns":"ns","scheduler.timeslices":"count",
            "voluntary_switches":"count","involuntary_switches":"count"}}),
    )
}

pub(crate) fn rows(root: &Instance) -> Result<Vec<Value>> {
    let pid = root.pid;
    let first = sample(pid)?.instance;
    root.verify(&first)?;
    let native = native_abi(pid);
    let mut rows = Vec::new();
    let path = std::path::PathBuf::from(format!("/proc/{pid}"));
    for entry in fs::read_dir(path.join("task"))? {
        if rows.len() >= 256 {
            rows.push(
                json!({"kind":"event","name":"io_incomplete","reason":"thread limit exceeded"}),
            );
            break;
        }
        let entry = entry?;
        let tid = entry
            .file_name()
            .to_str()
            .context("invalid task id")?
            .parse()?;
        rows.push(task(&entry.path(), tid, native).unwrap_or_else(|e| {
            json!({
            "kind":"event","name":"thread_unavailable","tid":tid,"reason":e.to_string()})
        }));
    }
    let mut files = Vec::new();
    match fs::read_dir(path.join("fd")) {
        Ok(entries) => {
            for entry in entries {
                if files.len() >= 256 {
                    rows.push(json!({"kind":"event","name":"io_incomplete","reason":"descriptor limit exceeded"}));
                    break;
                }
                let fd = entry?
                    .file_name()
                    .to_str()
                    .context("invalid descriptor")?
                    .parse()?;
                files.push(
                    descriptor(&path, fd)
                        .unwrap_or_else(|e| json!({"fd":fd,"unavailable":e.to_string()})),
                );
            }
        }
        Err(e) => rows.push(json!({"kind":"event","name":"io_incomplete","reason":e.to_string()})),
    }
    rows.push(
        json!({"kind":"event","name":"open_descriptors","scope":"leader_thread","descriptors":files,
        "meaning":"point observations. Positions, descriptors and paths can be reused."}),
    );
    let last = sample(pid)?.instance;
    first.verify(&last)?;
    ensure!(
        first.image_id == last.image_id,
        "image changed during syscall read"
    );
    Ok(rows)
}
