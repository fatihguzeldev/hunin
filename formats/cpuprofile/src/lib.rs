//! V8 CPU profiles contain samples of execution, not precise per-frame durations.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub fn decode(input: &[u8]) -> Result<Vec<Value>> {
    ensure!(
        input.len() <= 32 * 1024 * 1024,
        "profile exceeds byte limit"
    );
    let profile: Value = serde_json::from_slice(input)?;
    let nodes = profile["nodes"]
        .as_array()
        .context("missing profile nodes")?;
    let samples = profile["samples"]
        .as_array()
        .context("missing profile samples")?;
    let deltas = profile["timeDeltas"].as_array();
    ensure!(
        deltas.is_none_or(|d| d.len() == samples.len()),
        "sample timing cardinality mismatch"
    );
    let mut frames = HashMap::new();
    let mut parents = HashMap::new();
    let mut rows = vec![
        json!({"kind":"cpuprofile","decoder":"v8-v1","startTime":profile["startTime"],"endTime":profile["endTime"]}),
    ];
    for node in nodes {
        let id = node["id"].as_u64().context("invalid node id")?;
        let mut frame = node["callFrame"].clone();
        ensure!(frame.is_object(), "missing callFrame");
        frame["name"] = frame["functionName"].clone();
        frame["file"] = frame["url"].clone();
        frame["id"] = json!([
            frame["scriptId"],
            frame["url"],
            frame["lineNumber"],
            frame["columnNumber"],
            frame["functionName"]
        ]);
        ensure!(frames.insert(id, frame).is_none(), "duplicate node id");
        for child in node["children"].as_array().into_iter().flatten() {
            ensure!(
                parents
                    .insert(child.as_u64().context("invalid child id")?, id)
                    .is_none(),
                "ambiguous parent"
            );
        }
        rows.push(json!({"kind":"cpuprofile.node","node":node}));
    }
    ensure!(
        parents.keys().all(|id| frames.contains_key(id)),
        "missing child"
    );
    let mut done = HashSet::new();
    for &id in frames.keys() {
        let mut visited = HashSet::new();
        let mut current = id;
        while !done.contains(&current) {
            ensure!(visited.insert(current), "cyclic call tree");
            let Some(parent) = parents.get(&current) else {
                break;
            };
            current = *parent;
        }
        done.extend(visited);
    }
    let mut time = profile["startTime"].as_i64();
    let mut remaining = 128usize * 1024 * 1024;
    for (i, sample) in samples.iter().enumerate() {
        let mut id = sample.as_u64().context("invalid sample id")?;
        let mut stack = vec![];
        loop {
            ensure!(stack.len() < 4096, "stack depth exceeds limit");
            let frame = frames.get(&id).context("missing sample node")?;
            remaining = remaining
                .checked_sub(serde_json::to_vec(frame)?.len())
                .context("profile expansion exceeds limit")?;
            stack.push(frame);
            let Some(parent) = parents.get(&id) else {
                break;
            };
            id = *parent;
        }
        stack.reverse();
        let mut row = json!({"kind":"cpuprofile.sample","node":sample,"index":i,"name":"samples","value":1,"unit":"count","stack":stack});
        if let Some(d) = deltas {
            let delta = d[i].as_i64().context("invalid delta")?;
            row["delta_us"] = json!(delta);
            if let Some(previous) = time {
                let next = previous
                    .checked_add(delta)
                    .context("profile time overflow")?;
                row["time_ns"] = json!(next.checked_mul(1000).context("time conversion overflow")?);
                row["clock"] = json!("v8.monotonic");
                time = Some(next);
            }
        }
        rows.push(row);
    }
    Ok(rows)
}
