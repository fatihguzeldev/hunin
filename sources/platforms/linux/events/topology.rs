// A processor number is the kernel's logical CPU id. Capture only model and
// topology fields. Other /proc/cpuinfo fields (e.g. serials) are private.
use super::*;

fn models(text: &str) -> Result<Value> {
    let mut processors = json!({});
    let mut current = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            current = None;
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if key == "processor" {
            let index = value.parse::<u32>()?;
            let cpu = format!("cpu{index}");
            ensure!(
                processors.get(&cpu).is_none(),
                "duplicate processor {index}"
            );
            ensure!(
                processors.as_object().unwrap().len() < 1024,
                "processor limit exceeded"
            );
            processors[&cpu] = json!({"cpu":index});
            current = Some(cpu);
        } else if let Some(cpu) = &current
            && matches!(
                key,
                "model name"
                    | "vendor_id"
                    | "cpu family"
                    | "model"
                    | "stepping"
                    | "physical id"
                    | "core id"
                    | "CPU implementer"
                    | "CPU architecture"
                    | "CPU variant"
                    | "CPU part"
                    | "CPU revision"
                    | "uarch"
                    | "isa"
            )
        {
            ensure!(value.len() <= 1024, "oversized processor field");
            processors[cpu][key] = json!(value);
        }
    }
    ensure!(
        !processors.as_object().unwrap().is_empty(),
        "no logical processor records"
    );
    Ok(processors)
}

fn read() -> Result<Value> {
    let mut text = String::new();
    File::open("/proc/cpuinfo")?
        .take(4_194_305)
        .read_to_string(&mut text)?;
    ensure!(text.len() <= 4_194_304, "oversized cpuinfo");
    models(&text)
}

pub(crate) fn inventory() -> Value {
    let mut view = json!({"provider":"/proc/cpuinfo","scope":"visible model snapshot by logical CPU. no hotplug tracking",
        "online":fs::read_to_string("/sys/devices/system/cpu/online").ok().map(|s|s.trim().to_owned())});
    match read() {
        Ok(processors) => view["processors"] = processors,
        Err(e) => view["unavailable"] = json!(e.to_string()),
    }
    view
}

fn contains(list: &str, cpu: i32) -> Result<bool> {
    let mut found = false;
    for item in list.split(',') {
        let (a, b) = item.split_once('-').unwrap_or((item, item));
        let (a, b) = (a.parse::<u32>()?, b.parse::<u32>()?);
        ensure!(a <= b, "invalid CPU range");
        found |= (a..=b).contains(&(cpu as u32));
    }
    Ok(found)
}

pub(super) fn bind(event: &mut Event, cpu: i32, profile: &Value) -> Result<()> {
    let online = profile["online"]
        .as_str()
        .ok_or_else(|| io::Error::other("cannot verify online CPUs"))?;
    if !contains(online, cpu)? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("logical CPU {cpu} is offline or unavailable"),
        )
        .into());
    }
    if let Some(list) = event.native["cpus"].as_str() {
        ensure!(
            contains(list, cpu)?,
            "logical CPU {cpu} outside PMU CPU list {list}"
        );
    }
    event.cpu = Some(cpu);
    event.native["processor"] = profile["processors"][format!("cpu{cpu}")].clone();
    Ok(())
}

#[test]
fn heterogeneous_processors_and_sparse_pmu_membership() {
    let profile = json!({"online":"2-4,6","processors":models(
        "processor: 2\nCPU part: 0x123\nSerial: ignored\n\nprocessor: 6\nCPU part: 0x456\n").unwrap()});
    assert_eq!(
        profile["processors"]["cpu2"],
        json!({"cpu":2,"CPU part":"0x123"})
    );
    assert!(models("processor: 0\nprocessor: 0").is_err());
    let mut event = defaults().remove(0);
    event.native["cpus"] = json!("1,6-8");
    assert!(bind(&mut event, 2, &profile).is_err());
    assert!(bind(&mut event, 7, &profile).is_err());
    bind(&mut event, 6, &profile).unwrap();
    assert_eq!(event.native["processor"]["CPU part"], "0x456");
    for invalid in ["6-1", "6,1-", "6,", "6,7-8-9"] {
        assert!(contains(invalid, 6).is_err());
    }
}
