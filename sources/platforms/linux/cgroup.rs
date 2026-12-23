//! The process selects a cgroup. Counters belong to the group and its
//! descendants, including unrelated work. Only the observer's view is used.
use super::*;
use std::{
    io::Read,
    path::{Component, Path, PathBuf},
};

const ROOT: &str = "/sys/fs/cgroup";
fn read(path: &Path) -> Result<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(65537).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 65536, "cgroup read exceeded 64 KiB");
    Ok(String::from_utf8(bytes)?)
}

fn group(proc: &Path) -> Result<PathBuf> {
    let text = read(&proc.join("cgroup"))?;
    let relative = text
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .context("no visible cgroup v2 membership")?;
    ensure!(
        Path::new(relative)
            .components()
            .all(|p| matches!(p, Component::Normal(_))),
        "cgroup outside the observer namespace"
    );
    Ok(Path::new(ROOT).join(relative))
}

pub fn mounted() -> bool {
    read(Path::new("/proc/self/mountinfo")).is_ok_and(|text| {
        text.lines().any(|line| {
            line.contains(" - cgroup2 ") && line.split_whitespace().skip(3).take(2).eq(["/", ROOT])
        })
    })
}

pub fn rows(instance: &Instance) -> Result<Vec<Value>> {
    let pid = instance.pid;
    instance.verify(&sample(pid)?.instance)?;
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let dir = group(&proc)?;
    ensure!(mounted(), "expected a visible cgroup v2 root");
    let meta = fs::metadata(&dir)?;
    let identity = (meta.dev(), meta.ino());
    let namespace = fs::read_link("/proc/self/ns/cgroup")?;
    let boot = read(Path::new("/proc/sys/kernel/random/boot_id"))?;
    let group_id = format!(
        "cgroup2:{}:{}:{}:{}",
        boot.trim(),
        namespace.display(),
        identity.0,
        identity.1
    );
    let membership = || -> Result<()> {
        let id = pid.to_string();
        ensure!(
            read(&dir.join("cgroup.procs"))?.lines().any(|p| p == id),
            "unverified group membership"
        );
        Ok(())
    };
    membership()?;
    let cpu = read(&dir.join("cpu.stat"))?;
    let mut rows = Vec::new();
    let mut context = json!({
        "scope":"cgroup and descendants", "group_id":group_id,
        "membership":"verified at both endpoints, intervening movement unknown",
        "observer_cgroup_namespace":namespace,
        "member_cgroup_namespace":fs::read_link(proc.join("ns/cgroup")).ok(),
        "observer_pid_namespace":fs::read_link("/proc/self/ns/pid").ok(),
        "member_pid_namespace":fs::read_link(proc.join("ns/pid")).ok(),
        "path":dir.strip_prefix(ROOT)?, "identity_scope":"observed filesystem instance, inode reuse possible",
        "cpu_stat":cpu,"ancestor_limits":"unknown"
    });
    for (key, file) in [
        ("cpu_max", "cpu.max"),
        ("effective_cpus", "cpuset.cpus.effective"),
        ("memory_max", "memory.max"),
        ("memory_current", "memory.current"),
    ] {
        context[key] = json!(read(&dir.join(file)).ok().map(|s| s.trim().to_string()));
    }
    if let Some(limit) = context["cpu_max"].as_str() {
        let mut values = limit.split_whitespace();
        let quota = values.next().context("missing cpu.max quota")?;
        let period = values
            .next()
            .context("missing cpu.max period")?
            .parse::<u64>()?;
        ensure!(period > 0 && values.next().is_none(), "invalid cpu.max");
        context["quota_us"] = if quota == "max" {
            json!("max")
        } else {
            json!(quota.parse::<u64>()?)
        };
        context["period_us"] = json!(period);
    }
    for line in cpu.lines() {
        let mut fields = line.split_whitespace();
        let Some(key) = fields.next() else { continue };
        let unit = match key {
            "usage_usec" | "user_usec" | "system_usec" | "throttled_usec" | "burst_usec" => "us",
            "nr_periods" | "nr_throttled" | "nr_bursts" => "count",
            _ => continue,
        };
        let value = fields
            .next()
            .context("missing group counter")?
            .parse::<u64>()?;
        ensure!(fields.next().is_none(), "unexpected cpu.stat value");
        let mut row =
            json!({"kind":"metric","name":key,"quantity":"cumulative","unit":unit,"value":value});
        row.as_object_mut()
            .unwrap()
            .extend(context.as_object().unwrap().clone());
        rows.push(row);
    }
    ensure!(
        rows.iter().any(|r| r["name"] == "usage_usec"),
        "group usage unavailable"
    );
    membership()?;
    let after = fs::metadata(&dir)?;
    ensure!(
        identity == (after.dev(), after.ino()) && group(&proc)? == dir,
        "group changed while reading"
    );
    instance.verify(&sample(pid)?.instance)?;
    Ok(rows)
}
