// /sys/block contains whole block devices. Stacked virtual devices can still
// count the same transfer at multiple layers. Never sum these implicitly.
use super::*;
use std::path::Path;

fn counters(text: &str) -> Result<Value> {
    let words = text
        .split_ascii_whitespace()
        .map(str::parse::<u64>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(
        matches!(words.len(), 11 | 15 | 17..),
        "truncated block statistics"
    );
    let mut row = json!({"kind":"event","name":"disk_counters","scope":"system",
        "provider":"sysfs block stat","quantity":"cumulative",
        "definition":"whole block device, including unrelated tasks. stacked devices can overlap. request times can overlap and include waiting",
        "sector_bytes":512,"wraps":"unknown","window":"since kernel initialization or device reset",
        "native":words});
    for (n, key) in [
        "reads",
        "read_merges",
        "read_sectors",
        "read_ms",
        "writes",
        "write_merges",
        "write_sectors",
        "write_ms",
        "in_flight",
        "active_ms",
        "weighted_io_ms",
        "discards",
        "discard_merges",
        "discard_sectors",
        "discard_ms",
        "flushes",
        "flush_ms",
    ]
    .iter()
    .enumerate()
    .take(words.len())
    {
        if *key == "in_flight" {
            continue; // A gauge, published independently below.
        }
        row[*key] = json!(words[n]);
        row["units"][*key] = json!(if key.ends_with("_ms") {
            "ms"
        } else if key.ends_with("_sectors") {
            "sectors"
        } else {
            "count"
        });
        if let Some(operation) = key.strip_suffix("_sectors") {
            let bytes = format!("{operation}_bytes");
            row[&bytes] = json!(words[n].checked_mul(512));
            row["units"][&bytes] = json!("bytes");
            if row[&bytes].is_null() {
                row["byte_conversion_overflow"] = json!(true);
            }
        }
    }
    Ok(row)
}

fn read_device(path: &Path, name: &str, host: &str) -> Result<[Value; 2]> {
    let identity = || -> Result<_> {
        let id = fs::read_to_string(path.join("dev"))?;
        let (major, minor) = id.trim().split_once(':').context("invalid device number")?;
        let generation = fs::read_to_string(path.join("diskseq"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|n| *n > 0);
        Ok((major.parse::<u32>()?, minor.parse::<u32>()?, generation))
    };
    let current = identity()?;
    let mut row = counters(&fs::read_to_string(path.join("stat"))?)?;
    ensure!(
        identity()? == current,
        "device changed during disk statistics read"
    );
    let (major, minor, generation) = current;
    let mut gauge = json!({"kind":"gauge","name":"disk_in_flight","scope":"system",
        "quantity":"gauge","provider":"sysfs block stat","value":row["native"][8],"unit":"requests",
        "definition":"issued requests awaiting completion. excludes requests still queued before issue"});
    for value in [&mut row, &mut gauge] {
        value["host_id"] = json!(host);
        value["device"] = json!(format!(
            "{name}:{major}:{minor}:{}",
            generation.map_or_else(|| "unknown".into(), |n| n.to_string())
        ));
        value["device_name"] = json!(name);
        value["major"] = json!(major);
        value["minor"] = json!(minor);
        value["diskseq"] = json!(generation);
        if generation.is_none() {
            value["continuous"] = json!(false);
            value["continuity"] =
                json!("device generation unavailable. name and number may be reused");
        }
    }
    Ok([row, gauge])
}

pub(crate) fn rows(root: &Instance) -> Result<Vec<Value>> {
    root.verify(&sample(root.pid)?.instance)?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let host = format!("linux:boot:{}", boot.trim());
    let mut rows = Vec::new();
    for (i, entry) in fs::read_dir("/sys/block")?.enumerate() {
        let mut unavailable = |reason: String| {
            rows.push(json!({"kind":"event","name":"disk_incomplete",
            "scope":"system","host_id":host,"reason":reason}))
        };
        if i == 128 {
            unavailable("128 device limit reached".into());
            break;
        }
        match entry {
            Err(e) => unavailable(e.to_string()),
            Ok(entry) => {
                let Ok(name) = entry.file_name().into_string() else {
                    unavailable("non-UTF8 device name".into());
                    continue;
                };
                match read_device(&entry.path(), &name, &host) {
                    Ok(pair) => rows.extend(pair),
                    Err(e) => unavailable(format!("{name}: {e}")),
                }
            }
        }
    }
    ensure!(!rows.is_empty(), "no visible block devices");
    root.verify(&sample(root.pid)?.instance)?;
    Ok(rows)
}

#[test]
fn incomplete_fields_do_not_supply_queue_or_byte_totals() {
    let old = counters("1 2 3 4 5 6 7 8 9 10 11").unwrap();
    assert!(old.get("flush_ms").is_none());
    assert_eq!(old["write_bytes"], 7 * 512);
    assert_eq!(old["units"]["read_ms"], "ms");
    assert!(old.get("in_flight").is_none());
    assert!(counters("1 2 3 4 5 6 7 8 9 10 11 12").is_err());
    let large =
        counters("1 2 18446744073709551615 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18").unwrap();
    assert_eq!(large["read_sectors"], u64::MAX);
    assert!(large["read_bytes"].is_null());
    assert_eq!(large["native"][17], 18);
}

#[test]
fn missing_generation_cannot_establish_continuity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    fs::write(path.join("dev"), "8:0\n").unwrap();
    fs::write(path.join("stat"), "1 2 3 4 5 6 7 8 9 10 11").unwrap();
    let pair = read_device(path, "disk", "host").unwrap();
    assert_eq!(pair[0]["continuous"], false);
    assert_eq!(pair[1]["value"], 9);
    fs::write(path.join("diskseq"), "5\n").unwrap();
    let next = read_device(path, "disk", "host").unwrap();
    assert_eq!(next[0]["diskseq"], 5);
    assert_ne!(pair[0]["device"], next[0]["device"]);
}
