//! V8 CPU profiles contain samples of execution, not precise per-frame durations.
mod jsc;
mod mapping;
use anyhow::{Context, Result, ensure};
pub use jsc::sampling;
pub use mapping::bind_script;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub fn decode(input: &[u8]) -> Result<Vec<Value>> {
    decode_bound(input, None)
}

pub fn decode_bound(input: &[u8], binding: Option<&Value>) -> Result<Vec<Value>> {
    ensure!(
        input.len() <= 32 * 1024 * 1024,
        "profile exceeds byte limit"
    );
    let mut profile: Value = serde_json::from_slice(input)?;
    if let Some(scripts) = binding.and_then(|b| b.get("scripts")) {
        ensure!(profile.is_object(), "invalid CPU profile");
        profile["scripts"] = scripts.clone();
    }
    let mut rows = project(&profile, &mut (128usize * 1024 * 1024))?;
    if let Some(info) = binding {
        if info["runtime"] == "chromium" {
            let worker = info["worker"].is_string();
            ensure!(
                info["context"].is_string()
                    && if worker {
                        info["page_loader"].is_string() && info.get("frame").is_none()
                    } else {
                        info["loader"].is_string()
                    },
                "missing Chromium execution lifetime"
            );
            for row in &mut rows {
                for key in [
                    "runtime",
                    "engine",
                    "scope",
                    "target",
                    "page",
                    "page_loader",
                    "worker",
                    "frame",
                    "parent_frame",
                    "loader",
                    "browser_context",
                    "context",
                ] {
                    if let Some(value) = info.get(key) {
                        row[key] = value.clone();
                    }
                }
                if let Some(stack) = row.get_mut("stack").and_then(Value::as_array_mut) {
                    for frame in stack {
                        frame["id"] = json!([info["context"], frame["script_hash"], frame["id"]]);
                    }
                }
            }
            for key in [
                "version",
                "unassigned_scripts",
                "shared_resources",
                "included_samples",
                "excluded_samples",
                "discovered_ns",
                "started_ns",
                "stop_requested_ns",
                "stopped_ns",
            ] {
                if let Some(value) = info.get(key) {
                    rows[0][key] = value.clone();
                }
            }
            rows[0]["selection"] =
                json!("only selected context script leaves, deltas between retained samples");
            return Ok(rows);
        }
        let thread = info["worker"].as_u64().context("missing isolate")?;
        let context = format!("worker-{thread}");
        for key in ["version", "omitted_scripts", "module_status"] {
            if let Some(value) = info.get(key) {
                rows[0][key] = value.clone();
            }
        }
        if info["engine"] == "javascriptcore" {
            rows[0]["decoder"] = json!("javascriptcore-cpuprofile-v1");
        }
        for row in &mut rows {
            for key in ["pid", "runtime", "engine"] {
                row[key] = info[key].clone();
            }
            row["worker"] = json!(thread.to_string());
            row["context"] = json!(context);
            if let Some(stack) = row.get_mut("stack").and_then(Value::as_array_mut) {
                for frame in stack.iter_mut() {
                    frame["generation"] = json!([info["pid"], thread, frame["execution_context"]]);
                    if frame["scriptId"] == "0" && frame["url"] == "" {
                        frame["scope"] = json!("engine");
                    }
                }
                if let Some(id) = stack
                    .last()
                    .and_then(|frame| frame["execution_context"].as_u64())
                {
                    row["execution_context"] = json!(id);
                }
            }
            if info["engine"] == "javascriptcore" && row.get("clock").is_some() {
                row["clock"] = json!("javascriptcore.profile");
            }
        }
    }
    Ok(rows)
}

/// Decode a V8 profile with the enclosing trace's remaining expansion budget.
pub fn project(profile: &Value, remaining: &mut usize) -> Result<Vec<Value>> {
    let nodes = profile["nodes"]
        .as_array()
        .context("missing profile nodes")?;
    let samples = profile["samples"]
        .as_array()
        .context("missing profile samples")?;
    ensure!(
        nodes.len() + samples.len() <= 499_999,
        "profile exceeds record limit"
    );
    let deltas = profile
        .get("timeDeltas")
        .map(|d| d.as_array().context("invalid timing column"))
        .transpose()?;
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
        for key in [
            "original",
            "build",
            "mapping",
            "execution_context",
            "engine_sha256",
        ] {
            frame.as_object_mut().unwrap().remove(key);
        }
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
        if let Some(parent) = node.get("parent") {
            let parent = parent.as_u64().context("invalid parent id")?;
            ensure!(
                parents.insert(id, parent).is_none_or(|v| v == parent),
                "ambiguous parent"
            );
        }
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
        parents
            .iter()
            .all(|(id, p)| frames.contains_key(id) && frames.contains_key(p)),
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
    // JavaScriptCore exports epoch microseconds with fractional starts.
    // Keep the fraction separate so scaling a large f64 cannot round the
    // entire timestamp again. Accumulate deltas using integer arithmetic.
    let start = &profile["startTime"];
    let mut time = start.as_i64().map(|micros| (micros, 0));
    if time.is_none()
        && start.is_f64()
        && let Some(v) = start.as_f64()
    {
        time = Some((v.trunc() as i64, (v.fract() * 1000.).round() as i64));
    }
    mapping::apply(profile, &mut frames, &mut rows, remaining)?;
    for (i, sample) in samples.iter().enumerate() {
        let mut id = sample.as_u64().context("invalid sample id")?;
        let mut stack = vec![];
        loop {
            ensure!(stack.len() < 4096, "stack depth exceeds limit");
            let frame = frames.get(&id).context("missing sample node")?;
            *remaining = remaining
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
            if delta < 0 {
                row["time_order"] = json!("nonmonotonic");
            }
            if let Some((previous, nanos)) = time {
                let next = previous
                    .checked_add(delta)
                    .context("profile time overflow")?;
                row["time_ns"] = json!(
                    next.checked_mul(1000)
                        .and_then(|t| t.checked_add(nanos))
                        .context("time conversion overflow")?
                );
                row["clock"] = json!("v8.monotonic");
                time = Some((next, nanos));
            }
        }
        rows.push(row);
    }
    Ok(rows)
}
