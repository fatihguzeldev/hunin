//! Native browser JSON exports. Timestamps stay in their source clock.
//! A thread identifier or page label alone establishes no application attribution.
mod profiles;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

fn nanos(value: &Value, scale: i64) -> Result<i64> {
    if let Some(n) = value.as_i64() {
        return n.checked_mul(scale).context("browser time overflow");
    }
    let n = value.as_f64().context("invalid timestamp")? * scale as f64;
    ensure!(
        n.abs() < (1u64 << 53) as f64,
        "timestamp precision exceeded"
    );
    Ok(n.round() as i64)
}

pub fn chromium(bytes: &[u8]) -> Result<Vec<Value>> {
    let input: Value = serde_json::from_slice(bytes)?;
    let events = input
        .get("traceEvents")
        .unwrap_or(&input)
        .as_array()
        .context("missing traceEvents array")?;
    ensure!(events.len() <= 500_000, "trace exceeds event limit");
    let mut rows = vec![];
    for (index, event) in events.iter().enumerate() {
        let phase = event["ph"].as_str().context("missing trace phase")?;
        let mut row = json!({"kind":"chromium.trace","decoder":"trace-event-v1","index":index,"native":event,
            "pid":event["pid"],"worker":event["tid"],"name":event["name"],"phase":phase,
            "category":event["cat"],"clock":"chromium.trace","source_time_unit":"us"});
        if let Some(ts) = event.get("ts") {
            let t = nanos(ts, 1000)?;
            if phase == "X" {
                let d = nanos(&event["dur"], 1000)?;
                ensure!(d >= 0, "negative trace duration");
                row["start_ns"] = json!(t);
                row["end_ns"] = json!(t.checked_add(d).context("trace end overflow")?);
            } else {
                row["time_ns"] = json!(t);
            }
        }
        rows.push(row);
    }
    profiles::append(events, &mut rows)?;
    Ok(rows)
}

fn index(value: &Value) -> Result<usize> {
    Ok(usize::try_from(
        value.as_u64().context("expected table index")?,
    )?)
}

fn cell<'a>(table: &Value, row: &'a Value, key: &str) -> Result<&'a Value> {
    row.get(index(&table["schema"][key])?)
        .with_context(|| format!("missing Gecko column {key}"))
}

fn gecko_frame(table: &Value, frame: &Value, worker: &str, frame_id: usize, name: &str) -> Value {
    let mut out = json!({"id":[worker,frame_id],"frame_index":frame_id});
    if name
        .strip_prefix("0x")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        out["address"] = json!(name);
    } else {
        out["name"] = json!(name);
    }
    for key in [
        "innerWindowID",
        "line",
        "column",
        "implementation",
        "category",
        "subcategory",
    ] {
        if let Ok(value) = cell(table, frame, key)
            && value.is_u64()
        {
            out[key] = value.clone();
        }
    }
    // A script location and source id in a window can recur in the frame
    // table for each sampled PC. Keep each native position navigable.
    if let Some((location, source)) = name.strip_suffix(']').and_then(|s| s.rsplit_once('['))
        && source.parse::<u64>().is_ok()
        && location.contains("://")
        && out["innerWindowID"].as_u64().is_some_and(|n| n != 0)
    {
        out["id"] = json!([worker, out["innerWindowID"], name]);
    }
    out
}

pub fn firefox(bytes: &[u8]) -> Result<Vec<Value>> {
    let profile: Value = serde_json::from_slice(bytes)?;
    let mut pending = vec![&profile];
    let mut result = vec![];
    let mut remaining = 128usize * 1024 * 1024;
    let mut count = 0;
    while let Some(process) = pending.pop() {
        count += 1;
        ensure!(count <= 128, "too many Gecko processes");
        ensure!(
            process["meta"]["version"] == 36,
            "unsupported Gecko version, expected 36"
        );
        ensure!(
            process["meta"]["sampleUnits"]["time"] == "ms",
            "unsupported Gecko time unit"
        );
        let target = format!("gecko-{count}");
        let clock = format!("{target}.relative");
        if let Some(children) = process.get("processes") {
            pending.extend(
                children
                    .as_array()
                    .context("malformed process list")?
                    .iter()
                    .rev(),
            );
        }
        result.push(json!({"kind":"gecko.process","target":target,"clock":clock,"meta":process["meta"],"decoder":"gecko-36","time_rounding_ns":0.5}));
        for (thread, t) in process["threads"]
            .as_array()
            .context("missing Gecko threads")?
            .iter()
            .enumerate()
        {
            let worker = format!("{target}.{thread}");
            let samples = &t["samples"];
            let stacks = &t["stackTable"];
            let frames = &t["frameTable"];
            let names = t["stringTable"]
                .as_array()
                .context("missing string dictionary")?;
            result.push(json!({"kind":"gecko.thread","target":target,"worker":worker,"native":t}));
            for (i, sample) in samples["data"]
                .as_array()
                .context("missing sample data")?
                .iter()
                .enumerate()
            {
                let mut id = cell(samples, sample, "stack")?;
                let time = cell(samples, sample, "time")?;
                let mut stack = vec![];
                while !id.is_null() {
                    ensure!(stack.len() < 4096, "cyclic or excessively deep stack");
                    let link = stacks["data"]
                        .get(index(id)?)
                        .context("missing stack node")?;
                    let frame_id = index(cell(stacks, link, "frame")?)?;
                    let frame = frames["data"].get(frame_id).context("missing frame")?;
                    let location = index(cell(frames, frame, "location")?)?;
                    let name = names
                        .get(location)
                        .and_then(Value::as_str)
                        .context("missing frame location")?;
                    remaining = remaining
                        .checked_sub(name.len() * 2 + 256)
                        .context("Gecko frame expansion exceeds limit")?;
                    stack.push(gecko_frame(frames, frame, &worker, frame_id, name));
                    id = cell(stacks, link, "prefix")?;
                }
                stack.reverse();
                result.push(json!({"kind":"gecko.sample","target":target,"worker":worker,"tid":t["tid"],"pid":t["pid"],
                    "index":i,"clock":clock,"time_ms":time,"time_ns":nanos(time,1_000_000)?,
                    "stack":stack,"value":1,"name":"samples","unit":"count"}));
            }
        }
    }
    Ok(result)
}
