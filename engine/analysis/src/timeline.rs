// Timeline navigation and selection use the same typed identity. Missing and
// explicit null are different, as are integer, string and composite identifiers.
use super::{statistics::number, time};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

pub(super) fn track(row: &Value) -> Value {
    let mut track = json!({"clock_id":time::clock(row),"time_unit":time::tick_unit(row)});
    for key in [
        "_recording",
        "_source",
        "_generation",
        "_artifact",
        "source_generation",
        "epoch",
        "clock_origin_ns",
        "time_origin_ms",
        "tick_unit",
        "ticks_per_second",
        "target",
        "scope",
        "pid",
        "thread",
        "tid",
        "worker",
        "identity",
        "producer",
        "task",
        "operation",
        "context",
        "frame_id",
        "device",
        "registry_id",
        "queue_id",
        "stream",
        "queue",
        "pass",
        "execution",
        "replay",
        "kind",
        "name",
        "quantity",
        "unit",
    ] {
        if let Some(value) = row.get(key) {
            track[key] = value.clone();
        }
    }
    track
}

pub(super) fn matches(row: &Value, requested: &Value) -> bool {
    time::has_timestamp(row) && &track(row) == requested
}

pub(super) fn validate(requested: &Value) -> Result<()> {
    ensure!(
        matches!(requested["time_unit"].as_str(), Some("ticks" | "ns"))
            && requested.get("clock_id").is_some(),
        "track must be the complete _timeline.track from a timeline observation"
    );
    Ok(())
}

pub(super) fn project(
    row: &Value,
    (lo, hi): (i128, i128),
    interval: Option<(i128, i128)>,
) -> Result<Value> {
    let mut point = row.clone();
    let stamp = time::tick(row)?;
    let mut detail = json!({"track":track(row),"at":stamp.map(number).transpose()?,
        "bounds":[number(lo)?,number(hi)?]});
    match time::span(row)? {
        None if stamp.is_none() => detail["shape"] = json!("bounded"),
        None => detail["shape"] = json!("incomplete"),
        Some((start, end)) if start < end => {
            detail["shape"] = json!("span");
            detail["end"] = number(end)?;
            if let Some((left, right)) = interval {
                detail["intersection"] = json!([number(start.max(left))?, number(end.min(right))?]);
            }
        }
        _ => detail["shape"] = json!("point"),
    }
    point["_timeline"] = detail;
    // Keep the original timeline projections available to existing clients.
    if row["clock"].is_null() && row["clock_id"].is_null() {
        point["clock_id"] = time::clock(row);
    }
    if let Some(stamp) = stamp
        && row["time_ns"].is_null()
        && row["start_ns"].is_null()
        && time::tick_unit(row) == "ns"
    {
        point["time_ns"] = number(stamp)?;
    }
    Ok(point)
}
