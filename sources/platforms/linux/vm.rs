// The kernel exposes distinct accounting populations. Never add a mapped
// length to RSS or treat the sum of several working sets as unique pages.
use super::*;
use std::io::{BufRead, BufReader, Read};

fn fields(text: &str, status: bool) -> Result<Value> {
    let mut values = json!({});
    let mut units = json!({});
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.contains(' ')
            || (status
                && !key.starts_with("Vm")
                && !key.starts_with("Rss")
                && key != "HugetlbPages")
        {
            continue;
        }
        let mut fields = value.split_whitespace();
        let n = fields
            .next()
            .context("missing procfs field")?
            .parse::<u64>()?;
        let (value, unit) = match fields.next() {
            Some("kB") => (n.checked_mul(1024).context("size overflow")?, "bytes"),
            None => (n, "count"),
            _ => bail!("unexpected procfs memory unit"),
        };
        ensure!(
            fields.next().is_none() && values.get(key).is_none(),
            "ambiguous procfs memory field"
        );
        values[key] = json!(value);
        units[key] = json!(unit);
    }
    ensure!(
        values.as_object().is_some_and(|o| !o.is_empty()),
        "no memory fields"
    );
    Ok(json!({"native":values,"units":{"native":units}}))
}

fn read_fields(row: &mut Value, path: &str, status: bool) {
    match fs::read_to_string(path)
        .map_err(anyhow::Error::from)
        .and_then(|text| fields(&text, status))
    {
        Ok(mut data) => {
            row["native"] = data["native"].take();
            row["units"] = data["units"].take();
        }
        Err(e) => {
            row["name"] = json!("vm_incomplete");
            row["reason"] = json!(format!("{path}: {e}"));
        }
    }
}

fn pressure(text: &str) -> Result<Value> {
    let mut out = json!({});
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let key = fields.next().context("missing PSI class")?;
        ensure!(
            matches!(key, "some" | "full") && out.get(key).is_none(),
            "unexpected PSI class"
        );
        for field in fields {
            let (name, value) = field.split_once('=').context("invalid PSI field")?;
            ensure!(out[key].get(name).is_none(), "duplicate PSI field");
            out[key][name] = if name == "total" {
                json!(value.parse::<u64>()?)
            } else {
                let n = value.parse::<f64>()?;
                ensure!(
                    (0.0..=100.0).contains(&n) && matches!(name, "avg10" | "avg60" | "avg300"),
                    "unknown PSI average"
                );
                json!(n)
            };
        }
        ensure!(out[key]["total"].is_u64(), "incomplete PSI class");
    }
    ensure!(out["some"].is_object(), "missing some stall total");
    Ok(out)
}

fn mappings(pid: u32) -> Result<Value> {
    let file = fs::File::open(format!("/proc/{pid}/maps"))?;
    let mut reader = BufReader::new(file.take(4 << 20));
    let mut bytes = Vec::new();
    let mut ranges = Vec::new();
    let mut end = 0u64;
    let mut mapped = 0u64;
    let mut shared = 0u64;
    let reason = loop {
        bytes.clear();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break (reader.get_ref().limit() == 0).then_some("mapping byte limit");
        }
        if ranges.len() == 1024 || bytes.last() != Some(&b'\n') {
            break Some("mapping count or byte limit");
        }
        // A path may contain non-UTF8 bytes. Consume only the ranges and permissions.
        let mut parts = bytes.split(|b| *b == b' ');
        let (a, b) = std::str::from_utf8(parts.next().unwrap())?
            .split_once('-')
            .context("invalid mapping")?;
        let start = u64::from_str_radix(a, 16)?;
        let next = u64::from_str_radix(b, 16)?;
        if start < end || start >= next {
            break Some("mapping changed during read");
        }
        end = next;
        let permissions = std::str::from_utf8(parts.next().context("missing mapping flags")?)?;
        ensure!(permissions.len() == 4, "invalid mapping flags");
        let size = next - start;
        mapped += size;
        if permissions.ends_with('s') {
            shared += size;
        }
        ranges.push(json!({"address":start,"size_bytes":size,"permissions":permissions}));
    };
    Ok(
        json!({"kind":"event","name":if reason.is_some(){"vm_incomplete"}else{"vm_regions"},
        "scope":"process","provider":"proc.maps","quantity":"gauge","complete":reason.is_none(),"reason":reason,
        "observed_mapped_bytes":mapped,"shared_mapping_bytes":shared,"region_count":ranges.len(),"regions":ranges,
        "units":{"observed_mapped_bytes":"bytes","shared_mapping_bytes":"bytes"},
        "meaning":"virtual ranges. shared flags describe mapping permissions, not shared resident page counts"}),
    )
}

pub(crate) fn rows(root: &Instance) -> Result<Vec<Value>> {
    let before = sample(root.pid)?;
    root.verify(&before.instance)?;
    let mut out = vec![
        json!({"kind":"metric","name":"virtual_memory","scope":"process","provider":"proc.stat",
        "value":before.native["vsize"],"quantity":"gauge","unit":"bytes","page_size":before.native["page_size"],"units":{"page_size":"bytes"}}),
    ];
    for key in ["minor_faults", "major_faults"] {
        out.push(json!({"kind":"metric","name":key,"scope":"process","provider":"proc.stat",
            "value":before.native[key],"quantity":"cumulative","unit":"count","window":"process lifetime excluding children"}));
    }
    for (file, name, meaning) in [
        (
            "status",
            "memory_status",
            "approximate RSS. VmHWM and VmPeak are high water marks for this address space and can predate recording. VmSwap excludes shared memory",
        ),
        (
            "smaps_rollup",
            "resident_breakdown",
            "RSS includes shared pages. PSS divides pages among mappings. values overlap, including dirty and clean breakdowns",
        ),
    ] {
        let mut row = json!({"kind":"event","name":name,"scope":"process","provider":format!("proc.{file}"),"quantity":"gauge","meaning":meaning});
        read_fields(
            &mut row,
            &format!("/proc/{}/{file}", root.pid),
            file == "status",
        );
        out.push(row);
    }
    out.push(mappings(root.pid).unwrap_or_else(|e| {
        json!({"kind":"event","name":"vm_incomplete",
        "scope":"process","provider":"proc.maps","reason":e.to_string()})
    }));
    let after = sample(root.pid)?;
    before.instance.verify(&after.instance)?;
    ensure!(
        before.instance.image_id == after.instance.image_id
            && before.instance.image == after.instance.image,
        "image changed during VM read"
    );
    for row in &mut out {
        row["image_id"] = json!(before.instance.image_id);
    }
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let host_id = format!("linux:boot:{}", boot.trim());
    let mut host = json!({"kind":"event","scope":"system","name":"host_vm","host_id":host_id,
        "provider":"/proc/meminfo","quantity":"gauge","meaning":"system as exposed by procfs. cgroup limits and shared process totals are separate"});
    read_fields(&mut host, "/proc/meminfo", false);
    out.push(host);
    let mut psi = json!({"kind":"event","scope":"system","name":"memory_pressure","host_id":host_id,
        "provider":"/proc/pressure/memory","meaning":"stall averages in percent over 10, 60 and 300 seconds. total is cumulative microseconds"});
    match fs::read_to_string("/proc/pressure/memory")
        .map_err(anyhow::Error::from)
        .and_then(|text| pressure(&text))
    {
        Ok(data) => {
            for key in ["some", "full"] {
                if data.get(key).is_some() {
                    psi["native"][key] = data[key].clone();
                    psi["units"]["native"][key] = json!({"total":"us","avg10":"percent","avg60":"percent","avg300":"percent"});
                }
            }
        }
        Err(e) => {
            psi["name"] = json!("vm_incomplete");
            psi["reason"] = json!(format!("memory PSI: {e}"));
        }
    }
    out.push(psi);
    Ok(out)
}

#[test]
fn memory_definitions_retain_units_and_reject_corrupt_fields() {
    let row = fields(
        "0001-0002 ---p 0000 00:00 0 [rollup]\nPss: 5 kB\nRss: 12 kB\n",
        false,
    )
    .unwrap();
    assert_eq!(row["native"]["Pss"], 5120);
    assert_eq!(row["units"]["native"]["Rss"], "bytes");
    for bad in [
        "Rss: 1 kB\nRss: 4 kB",
        "Pss: 12 bytes",
        "Swap: 18446744073709551615 kB",
    ] {
        assert!(fields(bad, false).is_err());
    }
    let psi = pressure("some avg10=1.5 avg60=1 avg300=0 total=802").unwrap();
    assert_eq!(psi["some"]["total"], 802);
    assert!(pressure("full total=1").is_err());
    assert!(pressure("some avg10=-1 total=1").is_err());
}
