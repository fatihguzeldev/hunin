// Host accounting is not a denominator for a selected process. The
// observed process supplies only the association and its own limits.
use super::*;
use std::{
    io::{BufRead, BufReader, Read},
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

fn counters(mut tokens: std::str::SplitAsciiWhitespace<'_>) -> Result<Value> {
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

fn units(counts: &Value) -> Value {
    let mut units = json!({});
    for key in counts.as_object().unwrap().keys() {
        units[key] = json!("ticks");
    }
    units
}

fn processors(mut input: impl BufRead, host: &mut Value) -> Result<()> {
    let mut line = String::new();
    let mut cpus = json!({});
    let mut fields = json!({});
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 || !line.starts_with("cpu") {
            break;
        }
        ensure!(line.ends_with('\n'), "truncated logical CPU line");
        let mut tokens = line.split_ascii_whitespace();
        let key = tokens.next().context("missing processor")?;
        ensure!(
            key.strip_prefix("cpu")
                .is_some_and(|s| s.parse::<u32>().is_ok())
                && cpus.get(key).is_none(),
            "invalid or duplicate processor"
        );
        ensure!(
            cpus.as_object().unwrap().len() < 1024,
            "logical processor limit reached"
        );
        let ticks = counters(tokens)?;
        fields[key] = units(&ticks);
        cpus[key] = ticks;
    }
    ensure!(
        !cpus.as_object().unwrap().is_empty(),
        "missing logical CPU data"
    );
    host["processors"] = cpus;
    host["units"]["processors"] = fields;
    Ok(())
}

// Kernel sysfs counters may be absent, hidden, or replicated across CPU
// siblings. Keep them under the original logical CPU without summing.
fn thermal(root: &Path, host: &Value) -> Result<Value> {
    let processors = host["processors"]
        .as_object()
        .context("CPU list unavailable")?;
    let mut row = json!({"kind":"event","name":"host_thermal","scope":"system",
        "host_id":host["host_id"],"quantity":"cumulative","provider":"sysfs thermal_throttle",
        "counter_width":64,"wraps":"unknown","window":"since thermal vector initialization",
        "meaning":"package events may be counted by every processor in that package. missing files are not zero"});
    let mut keys = processors.keys().collect::<Vec<_>>();
    keys.sort_unstable_by_key(|cpu| cpu.trim_start_matches("cpu").parse::<u32>().ok());
    row["omitted_processors"] = json!(keys.len().saturating_sub(64));
    for cpu in keys.into_iter().take(64) {
        let base = root.join(cpu).join("thermal_throttle");
        if !base.is_dir() {
            continue;
        }
        for key in [
            "core_throttle_count",
            "package_throttle_count",
            "core_throttle_total_time_ms",
            "package_throttle_total_time_ms",
        ] {
            let reading = fs::read_to_string(base.join(key))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok());
            if let Some(n) = reading {
                row["processors"][cpu][key] = json!(n);
                row["units"]["processors"][cpu][key] =
                    json!(if key.ends_with("_ms") { "ms" } else { "count" });
            }
        }
    }
    ensure!(
        row["processors"].is_object(),
        "no readable thermal_throttle counters in the first 64 visible CPUs"
    );
    Ok(row)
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
    let mut stat = BufReader::new(fs::File::open("/proc/stat")?.take(512 << 10));
    stat.read_line(&mut line)?;
    let mut tokens = line.split_ascii_whitespace();
    ensure!(tokens.next() == Some("cpu"), "missing host CPU line");
    let ticks = counters(tokens)?;
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let online = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    ensure!(hz > 0, "missing procfs clock scale");
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let mut host = json!({"kind":"event","name":"host_cpu","scope":"system","host_id":format!("linux:boot:{}",boot.trim()),
        "provider":"/proc/stat","quantity":"cumulative","ticks":ticks,"units":{"ticks":units(&ticks)},"ticks_per_second":hz,
        "logical_processors_online":(online>0).then_some(online),"frequency":optional(frequency()),
        "meaning":"visible CPU totals including other tasks. Guest ticks are included in user and nice. iowait may decrease."});
    if let Err(e) = processors(stat, &mut host) {
        host["processors_unavailable"] = json!(e.to_string());
    }
    let thermal = thermal(Path::new("/sys/devices/system/cpu"), &host);
    root.verify(&sample(pid)?.instance)?;
    match thermal {
        Ok(row) => Ok(vec![constraints, host, row]),
        Err(error) => {
            host["thermal_unavailable"] = json!(error.to_string());
            Ok(vec![constraints, host])
        }
    }
}

#[test]
fn per_processor_reads_keep_kernel_numbers_and_reject_duplicate_or_short_lines() {
    let mut host = json!({});
    processors(
        b"cpu3 2 3 4 5\ncpu8 6 7 8 9\nintr 400\n".as_slice(),
        &mut host,
    )
    .unwrap();
    assert_eq!(host["processors"]["cpu8"]["user"], 6);
    assert_eq!(host["units"]["processors"]["cpu3"]["idle"], "ticks");
    assert!(host["processors"].get("cpu0").is_none());
    for input in [
        "cpu0 2 3 4 5\ncpu0 6 7 8 9\n",
        "cpu1 2 3 4 5",
        "cpu1 2 3 4\n",
    ] {
        let mut empty = json!({});
        assert!(processors(input.as_bytes(), &mut empty).is_err());
        assert!(empty.get("processors").is_none());
    }
}

#[test]
fn thermal_ignores_hidden_processors_and_withholds_missing_durations() {
    let sys = tempfile::tempdir().unwrap();
    let host = json!({"host_id":"test","processors":{"cpu0":{},"cpu1":{}}});
    assert!(thermal(sys.path(), &host).is_err());
    for i in 0..3 {
        let dir = sys.path().join(format!("cpu{i}/thermal_throttle"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("package_throttle_count"), "5\n").unwrap();
        fs::write(dir.join("core_throttle_count"), "0\n").unwrap();
        fs::write(dir.join("core_throttle_total_time_ms"), "-1").unwrap();
    }
    let row = thermal(sys.path(), &host).unwrap();
    assert_eq!(row["omitted_processors"], 0);
    assert_eq!(row["processors"]["cpu0"]["core_throttle_count"], 0);
    assert_eq!(row["processors"]["cpu1"]["package_throttle_count"], 5);
    assert_eq!(
        row["units"]["processors"]["cpu1"]["package_throttle_count"],
        "count"
    );
    assert!(row["processors"].get("cpu2").is_none());
    assert!(
        row["processors"]["cpu0"]
            .get("core_throttle_total_time_ms")
            .is_none()
    );
}
