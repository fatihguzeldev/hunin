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
            Ok(mut device) => {
                if device["selectable"] == true {
                    device["bindings"] = bindings(&device);
                }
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

fn layout(text: &str) -> Result<(usize, u64)> {
    let (word, ranges) = text.split_once(':').context("missing PMU bit range")?;
    let index = match word {
        "config" => 0,
        "config1" => 1,
        "config2" => 2,
        "config3" => 3,
        _ => bail!("unsupported PMU field {word}"),
    };
    let mut mask = 0u64;
    for range in ranges.split(',') {
        let (low, high) = range.split_once('-').unwrap_or((range, range));
        let (low, high) = (low.parse::<u32>()?, high.parse::<u32>()?);
        ensure!(low <= high && high < 64, "invalid PMU bit range");
        for bit in low..=high {
            ensure!(mask & (1 << bit) == 0, "overlapping PMU bit ranges");
            mask |= 1 << bit;
        }
    }
    Ok((index, mask))
}

fn terms<'a>(
    alias: Option<&'a str>,
    explicit: &'a Value,
) -> Result<BTreeMap<&'a str, Option<u64>>> {
    let mut supplied = BTreeMap::new();
    if let Some(alias) = alias {
        for pair in alias.split(',') {
            let (name, value) = pair.trim().split_once('=').unwrap_or((pair.trim(), "1"));
            let fixed = (value != "?").then(|| number(value)).transpose()?;
            ensure!(
                supplied.insert(name, fixed).is_none(),
                "ambiguous PMU alias"
            );
        }
    }
    if !explicit.is_null() {
        for (name, value) in explicit.as_object().context("expected PMU terms")? {
            let value = value.as_u64().context("expected unsigned PMU modifier")?;
            ensure!(
                supplied.insert(name, Some(value)).flatten().is_none(),
                "duplicate PMU term {name}"
            );
        }
    }
    ensure!(!supplied.is_empty(), "missing PMU event or terms");
    Ok(supplied)
}

struct Config {
    words: [u64; 3],
    config3: Option<u64>,
}

fn encode(formats: &Value, alias: Option<&str>, explicit: &Value) -> Result<Config> {
    let mut words = [0_u64; 4];
    let mut occupied = [0_u64; 4];
    for (name, value) in terms(alias, explicit)? {
        let mut value = value.with_context(|| format!("required PMU term {name} missing"))?;
        let text = formats[name]
            .as_str()
            .with_context(|| format!("unknown PMU term {name}"))?;
        let (index, mut mask) = layout(text)?;
        ensure!(occupied[index] & mask == 0, "overlapping PMU terms");
        occupied[index] |= mask;
        // As in perf's pmu_format_value, the lowest numbered set bit
        // receives the least significant input bit, even for split masks.
        while mask != 0 {
            words[index] |= (value & 1) << mask.trailing_zeros();
            value >>= 1;
            mask &= mask - 1;
        }
        ensure!(value == 0, "PMU modifier {name} exceeds its field");
    }
    Ok(Config {
        words: [words[0], words[1], words[2]],
        config3: (occupied[3] != 0).then_some(words[3]),
    })
}

// Discovery describes encoding, not kernel acceptance. Check aliases with
// required fields set to zero only to validate their bit layout.
fn bindings(device: &Value) -> Value {
    let formats = &device["format"];
    let mut result = json!({"terms":{},"aliases":{},"access":"encoding only. kernel acceptance and scheduling unchecked"});
    for (key, text) in formats.as_object().unwrap() {
        result["terms"][key] = match layout(text.as_str().unwrap()) {
            Ok((_, mask)) => json!({"bits":mask.count_ones(),"mask":format!("{mask:#x}")}),
            Err(e) => json!({"unsupported":e.to_string()}),
        };
    }
    for (name, alias) in device["events"].as_object().unwrap() {
        if name.ends_with(".scale") || name.ends_with(".unit") {
            continue;
        }
        let check = || -> Result<Value> {
            ensure!(valid_name(name), "unsupported PMU alias name");
            let alias = alias.as_str();
            let required: Vec<_> = terms(alias, &Value::Null)?
                .into_iter()
                .filter_map(|(name, value)| value.is_none().then_some(name))
                .collect();
            let mut zero = json!({});
            for field in &required {
                zero[*field] = json!(0);
            }
            let config = encode(formats, alias, &zero)?;
            Ok(json!({"required_terms":required,"requires_attr_v8":config.config3.is_some()}))
        };
        result["aliases"][name] = check().unwrap_or_else(|e| json!({"unsupported":e.to_string()}));
    }
    result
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
        let Config {
            words: [selector, config1, config2],
            config3,
        } = encode(&pmu["format"], alias, &req["terms"])?;
        event.event_type = id as u32;
        event.selector = selector;
        event.config1 = config1;
        event.config2 = config2;
        event.config3 = config3;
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
    assert_eq!(words.words, [0x000a_0004_17bc, u64::MAX, 68]);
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
fn parameterized_aliases_use_the_verified_layout_for_counting_and_sampling() {
    let pmu = json!({"name":"cpu","event_type":4,"selectable":true,
        "format":{"event":"config:0-7","mask":"config3:62-63,2,0","bad":"config4:0-3"},
        "events":{"window":"event=0x17,mask=?","window.unit":"transactions",
            "broken":"bad=0x1","unknown":"missing=0x1"}});
    let available = bindings(&pmu);
    assert_eq!(available["terms"]["mask"]["bits"], 4);
    assert_eq!(
        available["aliases"]["window"]["required_terms"],
        json!(["mask"])
    );
    assert_eq!(available["aliases"]["window"]["requires_attr_v8"], true);
    assert!(available["aliases"].get("window.unit").is_none());
    for unsupported in ["broken", "unknown"] {
        assert!(available["aliases"][unsupported]["unsupported"].is_string());
    }
    let mut event = Event::new("window".into(), 0, 0, Value::Null);
    for invalid in [json!({}), json!({"mask":16}), json!({"mask":1,"event":0})] {
        assert!(resolve(&mut event, &json!({"terms":invalid}), false, &pmu).is_err());
    }
    for (value, expected) in [(0, 0u64), (1, 1), (10, (1 << 63) | 4)] {
        resolve(&mut event, &json!({"terms":{"mask":value}}), false, &pmu).unwrap();
        assert_eq!(event.native["unit"], "transactions");
        for sampling in [true, false] {
            let attr = event.attr(sampling);
            assert_eq!(attr[0] >> 32, 136);
            assert_eq!(attr[1], 0x17);
            assert_eq!(attr[16], expected);
            assert!(attr[7..16].iter().all(|n| *n == 0));
        }
    }
    let cycles = &defaults()[0];
    assert_eq!(cycles.attr(false)[0] >> 32, 72);
    assert_eq!(cycles.attr(true)[0] >> 32, 112);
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
