// Host accounting is not a denominator for a selected process. The
// observed process supplies only the association and its own limits.
use super::*;
use std::{
    io::{BufRead, BufReader},
    path::Path,
};

fn frequency() -> Result<Value> {
    let mut policies = Vec::new();
    for entry in fs::read_dir("/sys/devices/system/cpu/cpufreq")? {
        let entry = entry?;
        let Some(number) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.strip_prefix("policy"))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        ensure!(policies.len() < 256, "too many CPU frequency policies");
        let text = |key: &str| {
            fs::read_to_string(entry.path().join(key))
                .ok()
                .map(|s| s.trim().to_owned())
        };
        let khz = |key| text(key).and_then(|s| s.parse::<u64>().ok());
        policies.push(json!({"policy":number,"related_cpus":text("related_cpus"),"driver":text("scaling_driver"),
            "hardware_khz":khz("cpuinfo_cur_freq"),"driver_khz":khz("scaling_cur_freq"),
            "minimum_khz":khz("scaling_min_freq"),"maximum_khz":khz("scaling_max_freq")}));
    }
    ensure!(!policies.is_empty(), "no cpufreq policy visible");
    Ok(
        json!({"policies":policies,"meaning":"driver frequency can be a requested state. Hardware readings require cpuinfo_cur_freq"}),
    )
}

fn counters(line: &str) -> Result<Value> {
    let mut tokens = line.split_ascii_whitespace();
    ensure!(tokens.next() == Some("cpu"), "missing host CPU line");
    let mut data = json!({});
    for name in [
        "user",
        "nice",
        "system",
        "idle",
        "iowait",
        "irq",
        "softirq",
        "steal",
        "guest",
        "guest_nice",
    ] {
        if let Some(n) = tokens.next() {
            data[name] = json!(n.parse::<u64>()?);
        }
    }
    ensure!(data["idle"].is_u64(), "missing host CPU counters");
    Ok(data)
}

fn limits(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path.join("limits"))?;
    let headings = text.lines().next().context("missing limits header")?;
    let soft = headings.find("Soft Limit").context("missing soft limit")?;
    let hard = headings.find("Hard Limit").context("missing hard limit")?;
    let units = headings.find("Units").context("missing units")?;
    let mut result = json!({});
    for row in text.lines().skip(1) {
        let name = row.get(..soft).context("malformed limit name")?.trim();
        let field = |s: &str| -> Result<Value> {
            match s.trim() {
                "unlimited" => Ok(json!("unlimited")),
                v => Ok(json!(v.parse::<u64>()?)),
            }
        };
        result[name] = json!({"soft":field(row.get(soft..hard).context("missing soft limit")?)?,
            "hard":field(row.get(hard..units).context("missing hard limit")?)?,"unit":row.get(units..).unwrap_or("").trim()});
    }
    Ok(result)
}

fn optional(value: Result<Value>) -> Value {
    value.unwrap_or_else(|e| json!({"unavailable":e.to_string()}))
}

pub(crate) fn rows(root: &Instance) -> Result<Vec<Value>> {
    let pid = root.pid;
    root.verify(&sample(pid)?.instance)?;
    let path = std::path::PathBuf::from(format!("/proc/{pid}"));
    let status = fs::read_to_string(path.join("status")).unwrap_or_default();
    let field = |key| {
        status
            .lines()
            .find_map(|s| s.strip_prefix(key).map(str::trim))
    };
    let namespace = |p: &Path, name: &str| fs::read_link(p.join("ns").join(name)).ok();
    let constraints = json!({"kind":"event","name":"process_limits","scope":"process",
        "limits":optional(limits(&path)),"leader_allowed_cpus":field("Cpus_allowed_list:"),
        "visible_pid_chain":field("NSpid:"),"pid_namespace":namespace(&path,"pid"),
        "mount_namespace":namespace(&path,"mnt"),"observer_pid_namespace":namespace(Path::new("/proc/self"),"pid")});
    let mut line = String::new();
    BufReader::new(fs::File::open("/proc/stat")?).read_line(&mut line)?;
    let ticks = counters(&line)?;
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let online = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    ensure!(hz > 0, "missing procfs clock scale");
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let host = json!({"kind":"event","name":"host_cpu","scope":"system","host_id":format!("linux:boot:{}",boot.trim()),
        "provider":"/proc/stat","quantity":"cumulative","ticks":ticks,"ticks_per_second":hz,
        "logical_processors_online":(online>0).then_some(online),"frequency":optional(frequency()),
        "meaning":"visible CPU totals including other tasks. Guest ticks are included in user and nice. iowait may decrease."});
    root.verify(&sample(pid)?.instance)?;
    Ok(vec![constraints, host])
}
