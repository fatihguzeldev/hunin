//! Per-observation GPU projections. No matching by kernel name or host time.
//! A host wait, a device interval and a unit counter remain different facts.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

fn positive(row: &Value, name: &str) -> Result<u64> {
    row[name]
        .as_u64()
        .filter(|n| *n > 0 && *n <= u32::MAX.into())
        .with_context(|| format!("invalid device property {name}"))
}

fn seconds(row: &Value, start: &str, end: &str) -> Result<f64> {
    let a = row[start]
        .as_f64()
        .with_context(|| format!("missing {start}"))?;
    let b = row[end]
        .as_f64()
        .with_context(|| format!("missing {end}"))?;
    ensure!(
        a >= 0. && b >= a && b.is_finite(),
        "invalid interval {start} through {end}"
    );
    Ok(b - a)
}

fn bandwidth(bytes: &Value, seconds: f64) -> Result<Value> {
    let n = bytes.as_u64().context("byte count required")?;
    if seconds == 0. {
        return Ok(json!({"bytes":n,"reason":"zero duration"}));
    }
    let rate = n as f64 / seconds;
    ensure!(rate.is_finite(), "bandwidth overflow");
    Ok(
        json!({"bytes":n,"seconds":seconds,"bytes_per_second":rate,"arithmetic":"binary64, original inputs retained"}),
    )
}

fn metal(row: &Value) -> Result<Value> {
    let duration = seconds(row, "gpu_start_s", "gpu_end_s")?;
    let host_wait = seconds(row, "wait_begin_s", "wait_end_s")?;
    let mut result = json!({"device_execution_s":duration,"host_wait_s":host_wait,
        "scope":"command_buffer","counter_scope":row["counter_scope"],"counter_set":row["counter_set"],
        "queue_delay":null,"device_work":row["operation"],"draw_attribution":null});
    if let Some(bytes) = row.get("requested_bytes") {
        result["requested_command_bandwidth"] = bandwidth(bytes, duration)?;
    }
    let stages: &[&str] = match row["counter_scope"].as_str() {
        Some("compute_encoder") => &["compute"],
        Some("blit_encoder") => &["blit"],
        Some("render_encoder") => &["vertex", "fragment"],
        _ => &[],
    };
    let names = row["available_counter_sets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|set| set["name"] == row["counter_set"])
        .and_then(|set| set["counters"].as_array());
    let Some((names, values)) = names.zip(row["raw_uint64_samples"].as_array()) else {
        result["counter_status"] = json!("missing dictionary or samples");
        return Ok(result);
    };
    if names.is_empty() || stages.is_empty() || values.len() != 2 * stages.len() * names.len() {
        result["counter_status"] = json!("unrecognized counter layout");
        return Ok(result);
    }
    let mut counters = vec![];
    for (stage, block) in stages.iter().zip(values.chunks_exact(2 * names.len())) {
        let (before, after) = block.split_at(names.len());
        for (i, name) in names.iter().enumerate() {
            let valid = [&before[i], &after[i]]
                .iter()
                .all(|v| v.as_u64().is_some_and(|n| n != u64::MAX));
            counters.push(
                json!({"stage":stage,"name":name,"start":before[i],"end":after[i],"valid":valid}),
            );
        }
    }
    result["counter_pairs"] = json!(counters);
    result["counter_status"] = json!("raw endpoints, counter continuity and units unverified");
    Ok(result)
}

fn cuda(row: &Value) -> Result<Value> {
    let mut result = json!({"scope":"stream","stream_interval_ms":row["value"],"device_work":row["operation"],
        "achieved_occupancy":null,"active_cycles":null});
    if [
        "theoretical_blocks_per_sm",
        "threads_per_block",
        "max_threads_per_sm",
        "warp_size",
    ]
    .iter()
    .any(|key| row.get(key).is_none())
    {
        result["reason"] = json!("missing launch or hardware limits");
        return Ok(result);
    }
    let warp = positive(row, "warp_size")?;
    let capacity = positive(row, "max_threads_per_sm")? / warp;
    let block_warps = positive(row, "threads_per_block")?.div_ceil(warp);
    let blocks = positive(row, "theoretical_blocks_per_sm")?;
    let resident = blocks * block_warps;
    ensure!(
        capacity > 0 && resident <= capacity,
        "inconsistent CUDA resident warp limits"
    );
    result["theoretical_occupancy"] = json!({"resident_warps_per_sm":resident,"maximum_warps_per_sm":capacity,
        "warps_per_block":block_warps,"blocks_per_sm":blocks,"fraction":resident as f64/capacity as f64,
        "scope":"resident warp limit at the supplied launch configuration, ignores insufficient grid size"});
    Ok(result)
}

pub fn project(row: &Value) -> Result<Option<Value>> {
    let result = match row["kind"].as_str() {
        Some("ncu.metric") => json!({"metric":row["name"],"value":row["value"],"unit":row["unit"],
            "reported":row["raw"],"scope":row["scope"],"pass":row["pass"],"calculation":row["calculation"]}),
        Some("nsys.activity") => {
            let mut result = json!({"scope":row["scope"],"start_ns":row["start_ns"],"end_ns":row["end_ns"],"clock":row["clock"],"correlation":row["correlation"]});
            if let Some(bytes) = row.get("transfer_bytes") {
                let seconds = row["duration_ns"]
                    .as_u64()
                    .context("missing GPU transfer duration")? as f64
                    / 1e9;
                result["elapsed_bandwidth"] = bandwidth(bytes, seconds)?;
            }
            result
        }
        _ if row["name"] == "gpu_execution"
            && row["scope"] == "command_buffer"
            && row["unit"] == "s" =>
        {
            metal(row)?
        }
        _ if row["name"] == "cuda_interval" && row["scope"] == "stream" && row["unit"] == "ms" => {
            cuda(row)?
        }
        _ => return Ok(None),
    };
    Ok(Some(result))
}
