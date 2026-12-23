//! Chromium writes a Profile on the sampled thread and ProfileChunk events
//! on a writer thread. The process and profile id identify one V8 call tree.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default)]
struct Trace<'a> {
    header: Option<&'a Value>,
    chunks: Vec<(usize, &'a Value)>,
    ambiguous: bool,
}

fn decode(trace: &Trace, remaining: &mut usize) -> Result<Vec<Value>> {
    ensure!(!trace.ambiguous, "reused profile identity");
    let start = trace.header.context("profile start unavailable")?;
    let mut nodes = vec![];
    let mut samples = vec![];
    let mut deltas = vec![];
    let mut origins = vec![];
    let mut previous = None;
    for (index, chunk) in &trace.chunks {
        let data = &chunk["args"]["data"];
        let stamp = chunk["ts"].as_i64().context("missing chunk time")?;
        ensure!(previous.is_none_or(|t| t <= stamp), "ambiguous chunk order");
        previous = Some(stamp);
        let cpu = &data["cpuProfile"];
        if let Some(batch) = cpu.get("nodes") {
            nodes.extend_from_slice(batch.as_array().context("invalid chunk nodes")?);
        }
        if let Some(batch) = cpu.get("samples") {
            let batch = batch.as_array().context("invalid sample list")?;
            ensure!(
                batch.len() + samples.len() <= 500_000,
                "too many trace samples"
            );
            let timing = data["timeDeltas"]
                .as_array()
                .context("missing chunk time deltas")?;
            ensure!(timing.len() == batch.len(), "mismatched sample times");
            samples.extend_from_slice(batch);
            deltas.extend_from_slice(timing);
            origins.extend((0..batch.len()).map(|i| (*index, i)));
        }
    }
    ensure!(!samples.is_empty(), "profile contains no samples");
    let mut profile = json!({"startTime":start["args"]["data"]["startTime"].as_i64().context("missing profile time")?});
    profile["nodes"] = Value::Array(nodes);
    profile["samples"] = Value::Array(samples);
    profile["timeDeltas"] = Value::Array(deltas);
    let decoded = hunin_cpuprofile::project(&profile, remaining)?;
    let mut rows = vec![];
    let generation = json!([start["pid"], start["id"]]);
    let generation_bytes = serde_json::to_vec(&generation)?.len() + 16;
    for mut row in decoded {
        if row["kind"] != "cpuprofile.sample" {
            continue;
        }
        let i = super::index(&row["index"])?;
        let (chunk, offset) = origins[i];
        row["kind"] = json!("chromium.sample");
        row["trace_index"] = json!(chunk);
        row["chunk_offset"] = json!(offset);
        row["pid"] = start["pid"].clone();
        row["worker"] = start["tid"].clone();
        row["profile_id"] = start["id"].clone();
        for frame in row["stack"].as_array_mut().context("missing V8 stack")? {
            frame["generation"] = generation.clone();
        }
        *remaining = remaining
            .checked_sub(320 + generation_bytes * row["stack"].as_array().unwrap().len())
            .context("trace expansion exceeds limit")?;
        rows.push(row);
    }
    Ok(rows)
}

pub(super) fn append(events: &[Value], rows: &mut Vec<Value>) -> Result<()> {
    let mut traces = BTreeMap::<String, Trace>::new();
    for (i, event) in events.iter().enumerate() {
        if event["ph"] != "P" || !matches!(event["name"].as_str(), Some("Profile" | "ProfileChunk"))
        {
            continue;
        }
        let identity = json!([event["pid"], event["id"]]).to_string();
        ensure!(
            identity.len() <= 128
                && event["pid"].is_i64()
                && event["tid"].is_i64()
                && (event["id"].is_string() || event["id"].is_u64()),
            "invalid profile identity"
        );
        let trace = traces.entry(identity).or_default();
        if event["name"] == "Profile" {
            trace.ambiguous = trace.header.replace(event).is_some();
        } else {
            trace.chunks.push((i, event));
        }
    }
    let mut remaining = 112usize * 1024 * 1024;
    for (key, trace) in traces {
        match decode(&trace,&mut remaining) {
            Ok(samples)=>rows.extend(samples),
            Err(error)=>rows.push(json!({"kind":"chromium.profile_error","profile":serde_json::from_str::<Value>(&key)?,
              "lost":true,"reason":error.to_string()})),
        }
        ensure!(rows.len() <= 500_000, "too many trace rows");
    }
    Ok(())
}
