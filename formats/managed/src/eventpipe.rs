mod runtime;
mod tasks;
use crate::{MAX_DEPTH, Rows};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

type Process = (u64, u64); // OS id, recording-local ETLX index

fn process(event: &Value) -> Option<Process> {
    Some((
        event["process"].as_u64().filter(|&pid| pid > 0)?,
        event["process_index"].as_u64()?,
    ))
}

fn bound_location(frame: &Value, binding: &Value) -> bool {
    // Older exports may report a profile-wide match. That is insufficient
    // to attribute a particular frame to a particular module.
    let Some(pdb) = frame["module_pdb"]
        .as_str()
        .filter(|s| !s.is_empty() && *s != "00000000-0000-0000-0000-000000000000")
    else {
        return false;
    };
    binding["matched_pdb"] == true
        && frame["source_mapping"] == "matched portable-pdb il sequence point"
        && frame["module_pdb_age"] == 1
        && frame["il_offset"]
            .as_u64()
            .is_some_and(|n| n <= i32::MAX as u64)
        && matches!(frame["token"].as_u64(), Some(0x0600_0001..=0x06ff_ffff))
        && binding["inputs"].as_array().is_some_and(|list| {
            list.len() <= 64 && list.iter().filter(|p| p["id"] == pdb).count() == 1
        })
}

fn id(row: &Value) -> Result<u64> {
    row["id"].as_u64().context("missing EventPipe index")
}
fn optional_id(item: &Value) -> Result<Option<u64>> {
    if item.is_null() {
        Ok(None)
    } else {
        Ok(Some(item.as_u64().context("invalid EventPipe reference")?))
    }
}
fn dictionary<'a>(data: &'a Value, key: &str) -> Result<BTreeMap<u64, &'a Value>> {
    let mut items = BTreeMap::new();
    for item in data[key]
        .as_array()
        .with_context(|| format!("missing {key}"))?
    {
        ensure!(
            items.insert(id(item)?, item).is_none(),
            "duplicate {key} index"
        );
    }
    Ok(items)
}
fn project_clock(event: &Value, origin: i64, frequency: u64) -> Result<i64> {
    let ticks = event["time_qpc"].as_i64().context("missing QPC ticks")?;
    let expected = (i128::from(ticks) - i128::from(origin)) * 1_000_000_000 / i128::from(frequency);
    let nanos = event["time_ns"]
        .as_i64()
        .context("missing EventPipe projection")?;
    ensure!(
        expected == i128::from(nanos),
        "inconsistent EventPipe time projection"
    );
    ensure!(
        event["uncertainty_ns"]
            .as_u64()
            .is_some_and(|n| n >= 1_000_000_000_u64.div_ceil(frequency)),
        "clock resolution understated"
    );
    Ok(nanos)
}

/// TraceEvent JSON export. The native event_id identifies an event *type*.
/// The distinct occurrence index, not that type, is the event key.
pub fn eventpipe(bytes: &[u8]) -> Result<Vec<Value>> {
    let mut data: Value = serde_json::from_slice(bytes)?;
    ensure!(
        data["format"] == "hunin-eventpipe-v1" && data["traceevent"] == "4.0.0",
        "unsupported EventPipe projection"
    );
    let frequency = data["frequency"]
        .as_u64()
        .filter(|f| *f > 0)
        .context("invalid EventPipe clock frequency")?;
    let origin = data["origin_qpc"].as_i64().context("invalid QPC origin")?;
    let lost = data["events_lost"]
        .as_u64()
        .context("missing EventPipe loss outcome")?;
    let mut out = Rows::default();
    let frames = dictionary(&data, "frames")?;
    let stacks = dictionary(&data, "stacks")?;
    let mut projections = BTreeMap::new();
    for (&index, &frame) in &frames {
        let mut projected = json!({"id":index,"name":frame["function"],"module":frame["module"],
            "address":frame["address"],"module_pdb":frame["module_pdb"],"token":frame["token"],
            "il_offset":frame["il_offset"]});
        if !frame["source_file"].is_null() || !frame["source_line"].is_null() {
            ensure!(
                frame["source_file"].is_string()
                    && frame["source_line"].as_u64().is_some_and(|n| n > 0),
                "invalid EventPipe source location"
            );
            if bound_location(frame, &data["source_binding"]) {
                projected["file"] = frame["source_file"].clone();
                projected["line"] = frame["source_line"].clone();
                projected["column"] = frame["source_column"].clone();
            }
        }
        let size = serde_json::to_vec(&projected)?.len();
        projections.insert(index, (projected, size));
        out.push(json!({"kind":"eventpipe.frame","native":frame}))?;
    }
    let mut links = BTreeMap::new();
    for (&index, &stack) in &stacks {
        let frame = stack["frame"]
            .as_u64()
            .context("invalid stack frame index")?;
        ensure!(frames.contains_key(&frame), "missing EventPipe frame");
        links.insert(index, (frame, optional_id(&stack["caller"])?));
        out.push(json!({"kind":"eventpipe.stack","native":stack}))?;
    }
    let mut depths = BTreeMap::new();
    for &index in links.keys() {
        let mut pending = vec![];
        let mut cursor = Some(index);
        let mut depth = 0;
        while let Some(id) = cursor {
            if let Some(&prior) = depths.get(&id) {
                ensure!(prior > 0, "cyclic EventPipe stack");
                depth = prior;
                break;
            }
            ensure!(pending.len() < MAX_DEPTH, "EventPipe stack too deep");
            depths.insert(id, 0);
            pending.push(id);
            cursor = links.get(&id).context("missing EventPipe caller")?.1;
        }
        ensure!(
            pending.len() + depth <= MAX_DEPTH,
            "EventPipe stack too deep"
        );
        for id in pending.into_iter().rev() {
            depth += 1;
            depths.insert(id, depth);
        }
    }
    let mut seen = BTreeSet::new();
    let mut remaining = 128usize * 1024 * 1024;
    let events = data["events"]
        .as_array()
        .context("missing EventPipe events")?;
    let ordered = lost == 0
        && events
            .windows(2)
            .all(|w| w[0]["time_qpc"].as_i64() <= w[1]["time_qpc"].as_i64());
    let mut runtime = runtime::Runtime::default();
    let tasks = tasks::Tasks::index(events, ordered);
    for event in events {
        let index = id(event)?;
        ensure!(seen.insert(index), "duplicate event index");
        let mut cursor = optional_id(&event["stack"])?;
        let mut stack = vec![];
        while let Some(id) = cursor {
            let &(frame, caller) = links.get(&id).context("unknown EventPipe stack")?;
            let (projection, size) = &projections[&frame];
            remaining = remaining
                .checked_sub(*size)
                .context("EventPipe expansion limit exceeded")?;
            stack.push(projection.clone());
            cursor = caller;
        }
        stack.reverse();
        let time = project_clock(event, origin, frequency)?;
        let mut row = json!({"kind":"eventpipe.event","native":event,"event_id":index,
            "clock":"eventpipe.relative","time_ns":time,"time_qpc":event["time_qpc"],
            "uncertainty_ns":event["uncertainty_ns"],"pid":event["process"],"worker":event["thread"],
            "provider":event["provider"],"name":event["name"]});
        runtime.project(event, &mut row, &mut stack, ordered);
        if event["provider"] == "Microsoft-DotNETCore-SampleProfiler"
            && event["name"] == "Thread/Sample"
        {
            row["kind"] = json!("eventpipe.sample");
            row["sample_type"] = event["payload"]["Type"].clone();
            ensure!(
                event["truncated"].is_null() || event["truncated"].is_boolean(),
                "invalid EventPipe truncation status"
            );
            row["truncated"] = event["truncated"].clone();
            row["stack"] = Value::Array(stack);
            row["unit"] = json!("count");
            row["value"] = json!(1);
        } else if !stack.is_empty() {
            row["event_stack"] = Value::Array(stack);
        }
        tasks.project(event, &mut row);
        out.push(row)?;
    }
    for key in ["events", "frames", "stacks"] {
        data.as_object_mut().unwrap().remove(key);
    }
    out.push(json!({"kind":"eventpipe.recording","decoder":"eventpipe-json-v4","native":data,"lost":lost>0,
        "samples":"thread snapshots include waiting threads. no scheduled CPU time",
        "stack_truncation":"unknown unless the recording reports it",
        "lifetime_matching":ordered,
        "task_scope":"recording-local ETLX process and thread indices, task ids within a process",
        "execution_task_scope":"snapshot inside matched TPL execution boundaries on this worker, includes waits",
        "task_durations":"elapsed time between unique reported boundaries, subject to clock uncertainty",
        "generation":"method load event index, where ETLX process, live module, PDB, token and address agree",
        "pause_scope":"execution engine suspended for GC until restart begins"}))?;
    Ok(out.rows)
}
