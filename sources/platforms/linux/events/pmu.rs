// sysfs exposes field bit positions, per-PMU aliases, modifiers and CPU
// masks. The kernel decides access and scheduling against the bound task.
use super::*;
use std::{collections::BTreeMap, path::Path};

const ROOT: &str = "/sys/bus/event_source/devices";

fn read(path: &Path) -> Result<String> {
    let mut text = String::new();
    File::open(path)?.take(8193).read_to_string(&mut text)?;
    ensure!(text.len() <= 8192, "oversized PMU definition");
    Ok(text.trim().to_owned())
}

fn entries(path: &Path, omitted: &mut Vec<String>) -> BTreeMap<String, String> {
    let mut data = BTreeMap::new();
    let dirs = match fs::read_dir(path) {
        Ok(dirs) => dirs,
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                omitted.push(format!("{}: {e}", path.display()));
            }
            return data;
        }
    };
    for entry in dirs {
        let item = entry.map_err(anyhow::Error::from).and_then(|entry| {
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid sysfs name"))?;
            Ok((
                name,
                read(&entry.path()).with_context(|| entry.path().display().to_string())?,
            ))
        });
        match item {
            Ok((key, value)) => {
                data.insert(key, value);
            }
            Err(e) => omitted.push(format!("{e:#}")),
        }
    }
    data
}

fn descriptor(path: &Path) -> Result<Value> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid PMU name")?;
    let kind = read(&path.join("type"))?.parse::<u32>()?;
    let mut omitted = Vec::new();
    let formats = entries(&path.join("format"), &mut omitted);
    let aliases = entries(&path.join("events"), &mut omitted);
    let caps = entries(&path.join("caps"), &mut omitted);
    // Distinguish an absent mask from an inaccessible one. A denied or
    // empty scope must not enable a PMU as an unrestricted CPU device.
    let mut fields = json!({});
    let mut scope_known = true;
    for key in [
        "cpumask",
        "cpus",
        "identifier",
        "nr_addr_filters",
        "perf_event_mux_interval_ms",
    ] {
        match read(&path.join(key)) {
            Ok(value) if !value.is_empty() => fields[key] = json!(value),
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) => {}
            other => {
                scope_known &= !matches!(key, "cpumask" | "cpus");
                let reason = other
                    .err()
                    .map_or_else(|| "empty value".into(), |e| e.to_string());
                omitted.push(format!("{key}: {reason}"));
            }
        }
    }
    // Only a CPU PMU with per-task scope may receive a selector. In
    // particular, do not convert an uncore event to a system-wide read.
    let cpu = kind >= 4
        && kind != 5
        && scope_known
        && fields["cpumask"].is_null()
        && (matches!(
            name,
            "cpu" | "cpu_core" | "cpu_atom" | "riscv_pmu" | "power"
        ) || name.starts_with("armv8_pmuv3")
            || name.starts_with("arm_cortex_")
            || (name.starts_with("apple_") && name.ends_with("_pmu")));
    Ok(
        json!({"name":name,"event_type":kind,"format":formats,"events":aliases,
        "caps":caps,"cpus":fields["cpus"],"cpumask":fields["cpumask"],"identifier":fields["identifier"],
        "perf_event_mux_interval_ms":fields["perf_event_mux_interval_ms"],
        "nr_addr_filters":fields["nr_addr_filters"],
        "address_filters":"inventory only. no address-range filter installation",
        "selectable":cpu,"scope_known":scope_known,"omitted":omitted,
        "scope":if cpu {"CPU PMU, task-bound probing only"}else if kind==SOFTWARE{"see software_events. no CPU PMU terms"}else{"inventory only, no per-task CPU PMU binding"}}),
    )
}

pub(super) fn policy(root: &Path) -> Value {
    let mut view = json!({"provider":root,"meaning":"kernel settings only. credentials, sandbox and task access remain unchecked"});
    for key in [
        "perf_event_paranoid",
        "perf_event_max_sample_rate",
        "perf_event_max_stack",
        "perf_event_max_contexts_per_stack",
        "perf_event_mlock_kb",
        "perf_cpu_time_max_percent",
    ] {
        match read(&root.join(key)).and_then(|s| Ok(s.parse::<i64>()?)) {
            Ok(value) => view["values"][key] = json!(value),
            Err(e) => view["unavailable"][key] = json!(e.to_string()),
        }
    }
    view
}

pub(super) fn inventory() -> Value {
    let devices = match fs::read_dir(ROOT) {
        Ok(items) => items,
        Err(error) => return json!({"path":ROOT,"error":error.to_string()}),
    };
    let mut known = BTreeMap::new();
    let mut omitted = Vec::new();
    for entry in devices {
        let data = entry.map_err(anyhow::Error::from).and_then(|entry| {
            descriptor(&entry.path()).with_context(|| entry.path().display().to_string())
        });
        match data {
            Ok(device) => {
                known.insert(device["name"].as_str().unwrap().to_owned(), device);
            }
            Err(e) => omitted.push(format!("{e:#}")),
        }
    }
    json!({"path":ROOT,"devices":known,"omitted":omitted})
}

fn number(text: &str) -> Result<u64> {
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Ok(u64::from_str_radix(hex, 16)?)
    } else {
        Ok(text.parse()?)
    }
}

// Each comma-separated range consumes the next low bits of the supplied
// value, including apertures split over multiple disjoint bit fields.
fn encode(formats: &Value, alias: Option<&str>, explicit: &Value) -> Result<[u64; 3]> {
    let mut supplied = BTreeMap::new();
    if let Some(alias) = alias {
        for pair in alias.split(',') {
            let (name, value) = pair.trim().split_once('=').unwrap_or((pair.trim(), "1"));
            ensure!(
                supplied.insert(name, number(value)?).is_none(),
                "ambiguous PMU alias"
            );
        }
    }
    if !explicit.is_null() {
        for (name, value) in explicit.as_object().context("expected PMU terms")? {
            ensure!(
                supplied
                    .insert(
                        name,
                        value.as_u64().context("expected unsigned PMU modifier")?
                    )
                    .is_none(),
                "duplicate PMU term {name}"
            );
        }
    }
    ensure!(!supplied.is_empty(), "missing PMU event or terms");
    let mut words = [0_u64; 3];
    let mut occupied = [0_u64; 3];
    for (name, mut value) in supplied {
        let (word, ranges) = formats[name]
            .as_str()
            .and_then(|s| s.split_once(':'))
            .with_context(|| format!("unknown PMU term {name}"))?;
        let index = match word {
            "config" => 0,
            "config1" => 1,
            "config2" => 2,
            _ => bail!("unsupported PMU field {word}"),
        };
        for range in ranges.split(',') {
            let (low, high) = range.split_once('-').unwrap_or((range, range));
            let (low, high) = (low.parse::<u32>()?, high.parse::<u32>()?);
            ensure!(low <= high && high < 64, "invalid PMU bit range");
            for bit in low..=high {
                ensure!(occupied[index] & (1 << bit) == 0, "overlapping PMU terms");
                occupied[index] |= 1 << bit;
                words[index] |= (value & 1) << bit;
                value >>= 1;
            }
        }
        ensure!(value == 0, "PMU modifier {name} exceeds its field");
    }
    Ok(words)
}

pub(super) fn bind(event: &mut Event, req: &Value, generic: bool) -> Result<()> {
    let name = req["pmu"].as_str().context("expected a PMU name")?;
    ensure!(valid_name(name), "invalid PMU name");
    let pmu = descriptor(&Path::new(ROOT).join(name))
        .with_context(|| format!("PMU {name} unavailable"))?;
    resolve(event, req, generic, &pmu)
}

fn resolve(event: &mut Event, req: &Value, generic: bool, pmu: &Value) -> Result<()> {
    let name = pmu["name"].as_str().context("missing PMU name")?;
    if pmu["scope_known"] == false {
        return Err(io::Error::other(format!("cannot verify CPU scope for PMU {name}")).into());
    }
    ensure!(
        pmu["selectable"] == true,
        "{name} has no supported per-task CPU PMU binding"
    );
    let id = pmu["event_type"].as_u64().unwrap();
    let alias = pmu["events"][&event.name].as_str();
    if alias.is_some() || req.get("terms").is_some() {
        ensure!(
            !generic || alias.is_some(),
            "raw PMU selectors require a distinct event name"
        );
        ensure!(
            !event.name.ends_with(".scale") && !event.name.ends_with(".unit"),
            "expected an event name"
        );
        let [selector, config1, config2] = encode(&pmu["format"], alias, &req["terms"])?;
        event.event_type = id as u32;
        event.selector = selector;
        event.config1 = config1;
        event.config2 = config2;
    } else {
        ensure!(generic, "unknown PMU event {}", event.name);
        // PERF_PMU_TYPE_SHIFT for a generic event on a specified PMU.
        event.selector |= id << 32;
    }
    event.pmu = Some(name.to_owned());
    event.native = json!({"pmu_type":id,"cpus":pmu["cpus"],"identifier":pmu["identifier"],
        "alias":alias,"terms":req["terms"],"format":pmu["format"],
        "scale":pmu["events"][format!("{}.scale",event.name)],"unit":pmu["events"][format!("{}.unit",event.name)]});
    Ok(())
}

#[test]
fn alias_and_modifiers_follow_the_kernel_format() {
    let format = json!({"event":"config:0-7,32-35","umask":"config:8-15",
        "edge":"config:18","filter":"config1:0-63","rank":"config2:2,6","overlap":"config:4"});
    let words = encode(
        &format,
        Some("event=0xabc,umask=0x17,edge"),
        &json!({"filter":u64::MAX,"rank":3}),
    )
    .unwrap();
    assert_eq!(words, [0x000a_0004_17bc, u64::MAX, 68]);
    for fields in [
        json!({"umask":256}),
        json!({"event":2}),
        json!({"missing":1}),
        json!({"overlap":0}),
    ] {
        assert!(encode(&format, Some("event=12"), &fields).is_err());
    }
}

#[test]
fn canonical_names_cannot_mask_an_unrelated_raw_selector() {
    let pmu = json!({"name":"cpu","event_type":4,"selectable":true,
        "format":{"event":"config:0-7","umask":"config:8-15"},"events":{"cpu_clock":"event=0x3c"}});
    let mut event = defaults().remove(1);
    assert!(resolve(&mut event, &json!({"terms":{"event":5}}), true, &pmu).is_err());
    resolve(&mut event, &json!({}), true, &pmu).unwrap();
    assert_eq!(event.selector, (4 << 32) | 1);
    let mut native = Event::new("cpu_clock".into(), 0, 0, Value::Null);
    resolve(&mut native, &json!({"terms":{"umask":7}}), false, &pmu).unwrap();
    assert_eq!((native.event_type, native.selector), (4, 0x73c));
}

#[test]
fn discovery_exposes_settings_and_withholds_inaccessible_cpu_scope() {
    let root = tempfile::tempdir().unwrap();
    let cpu = root.path().join("cpu");
    fs::create_dir(&cpu).unwrap();
    for (key, value) in [
        ("type", "4"),
        ("nr_addr_filters", "2"),
        ("perf_event_mux_interval_ms", "1"),
    ] {
        fs::write(cpu.join(key), value).unwrap();
    }
    let view = descriptor(&cpu).unwrap();
    assert_eq!(view["selectable"], true);
    assert_eq!(view["nr_addr_filters"], "2");
    assert_eq!(view["perf_event_mux_interval_ms"], "1");
    fs::create_dir(cpu.join("cpumask")).unwrap();
    let view = descriptor(&cpu).unwrap();
    assert_eq!(view["selectable"], false);
    assert!(view["omitted"][0].as_str().unwrap().contains("cpumask"));
    let error = resolve(&mut defaults()[0], &json!({}), true, &view).unwrap_err();
    assert!(error.is::<io::Error>());
    fs::write(root.path().join("perf_event_paranoid"), "-1\n").unwrap();
    fs::write(root.path().join("perf_event_max_stack"), "unknown").unwrap();
    let settings = policy(root.path());
    assert_eq!(settings["values"]["perf_event_paranoid"], -1);
    assert!(settings["unavailable"]["perf_event_max_stack"].is_string());
    assert!(settings["unavailable"]["perf_event_mlock_kb"].is_string());
}
