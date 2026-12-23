use super::{cell, index, nanos};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

// Gecko's label is the function's declaration, whereas the table's line and
// column are the sampled PC. Both use one-based positions on format 36.
pub(super) fn location(frame: &mut Value, label: &str) {
    let Some((name, point)) = label.strip_suffix(')').and_then(|s| s.rsplit_once(" (")) else {
        return;
    };
    let Some((point, column)) = point.rsplit_once(':') else {
        return;
    };
    let Some((url, line)) = point.rsplit_once(':') else {
        return;
    };
    let coordinate = |n: &str| n.parse::<u32>().ok()?.checked_sub(1);
    if let (Some(line), Some(column)) = (coordinate(line), coordinate(column)) {
        frame["native_name"] = frame["name"].take();
        frame["name"] = json!(name);
        frame["file"] = json!(url);
        frame["url"] = json!(url);
        frame["lineNumber"] = json!(line);
        frame["columnNumber"] = json!(column);
    }
}

pub(super) fn markers(
    thread: &Value,
    worker: &str,
    target: &str,
    clock: &str,
    rows: &mut Vec<Value>,
    remaining: &mut usize,
) -> Result<()> {
    let Some(table) = thread.get("markers") else {
        return Ok(());
    };
    let data = table["data"].as_array().context("invalid Gecko markers")?;
    ensure!(rows.len() + data.len() <= 500_000, "too many Gecko markers");
    for (i, marker) in data.iter().enumerate() {
        let col = |key| cell(table, marker, key);
        let label = thread["stringTable"]
            .get(index(col("name")?)?)
            .and_then(Value::as_str)
            .context("unknown marker name")?;
        *remaining = remaining
            .checked_sub(512 + label.len())
            .context("marker expansion exceeds limit")?;
        let phase = col("phase")?;
        let mut row = json!({"kind":"gecko.marker", "target":target,"pid":thread["pid"],"tid":thread["tid"],
            "worker":worker,"index":i,"name":label,"clock":clock,"phase":phase,"source_time_unit":"ms"});
        // The full marker, including unknown native fields, remains in this
        // worker's original marker table at the reported index.
        if let Ok(data) = col("data") {
            super::activity::gecko(&mut row, label, data);
            if let Some(kind) = data["type"].as_str().filter(|s| s.len() <= 256) {
                row["marker_type"] = json!(kind);
            }
            if let Some(window) = data["innerWindowID"].as_u64().filter(|n| *n != 0) {
                row["context"] = json!(window);
            }
        }
        let time = |key| nanos(col(key)?, 1_000_000);
        match phase.as_u64() {
            Some(0 | 2) => row["time_ns"] = json!(time("startTime")?),
            Some(1) => {
                row["start_ns"] = json!(time("startTime")?);
                row["end_ns"] = json!(time("endTime")?);
            }
            Some(3) => row["time_ns"] = json!(time("endTime")?),
            _ => row["timing_unresolved"] = json!("unknown marker phase"),
        }
        if let Ok(data) = col("data")
            && let Some(marker) = super::network::gecko(&row, data, thread)
        {
            *remaining = remaining
                .checked_sub(2048)
                .context("network marker expansion exceeds limit")?;
            rows.push(marker);
        }
        ensure!(rows.len() < 500_000, "too many Gecko rows");
        rows.push(row);
    }
    Ok(())
}
