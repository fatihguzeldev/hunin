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
    ensure!(
        seconds.is_finite() && seconds > 0.,
        "invalid bandwidth denominator"
    );
    if u128::from(n) != (n as f64) as u128 {
        return Ok(
            json!({"bytes":n,"seconds":seconds,"reason":"byte count exceeds exact floating precision"}),
        );
    }
    let rate = n as f64 / seconds;
    ensure!(rate.is_finite(), "bandwidth overflow");
    Ok(
        json!({"bytes":n,"seconds":seconds,"bytes_per_second":rate,"arithmetic":"binary64, original inputs retained"}),
    )
}

/// Interpolate only between paired device samples whose CPU readings fall
/// in the corresponding CACurrentMediaTime brackets expressed in ns.
fn metal_duration(row: &Value, start: u64, end: u64) -> Option<f64> {
    let [before, after] = row["clock_samples"].as_array()?.as_slice() else {
        return None;
    };
    let pair = |point: &Value| {
        let cpu = point["cpu"].as_u64()?;
        let host = point["host_before_ns"].as_u64()?..=point["host_after_ns"].as_u64()?;
        host.contains(&cpu).then_some((cpu, point["gpu"].as_u64()?))
    };
    let (cpu0, gpu0) = pair(before)?;
    let (cpu1, gpu1) = pair(after)?;
    let ns = cpu1.checked_sub(cpu0)?;
    let ticks = gpu1.checked_sub(gpu0)?;
    if start < gpu0 || end > gpu1 || ns == 0 || ticks == 0 || ns.max(ticks) > (1 << 53) {
        return None;
    }
    Some((end - start) as f64 * (ns as f64 / ticks as f64))
}

fn metal(row: &Value) -> Result<Value> {
    let duration = seconds(row, "gpu_start_s", "gpu_end_s")?;
    let host_wait = seconds(row, "wait_begin_s", "wait_end_s")?;
    let mut result = json!({"device_execution_s":duration,"host_wait_s":host_wait,
        "scope":"command_buffer","counter_scope":row["counter_scope"],"counter_set":row["counter_set"],
        "queue_delay":null,"device_work":row["operation"],"draw_attribution":null});
    for k in [
        "unified_memory",
        "device_allocated_bytes_after",
        "recommended_working_set_bytes",
        "sampling_effect",
        "clock_samples",
        "tile_width",
        "tile_height",
        "color_attachments",
        "declared_draws",
    ] {
        if let Some(value) = row.get(k) {
            result[k] = value.clone();
        }
    }
    result["gpu_interval_s"] = json!([row["gpu_start_s"], row["gpu_end_s"]]);
    result["host_wait_interval_s"] = json!([row["wait_begin_s"], row["wait_end_s"]]);
    if row.get("submit_s").is_some() {
        result["host_commit_s"] = json!(seconds(row, "submit_s", "wait_begin_s")?);
        result["host_elapsed_s"] = json!(seconds(row, "submit_s", "wait_end_s")?);
        result["commit_entry_to_device_start_s"] =
            json!(seconds(row, "submit_s", "gpu_start_s").ok());
        result["wait_cause"] = Value::Null;
    }
    if row["kernel_start_s"].as_f64().is_some_and(|v| v > 0.)
        && row["kernel_end_s"].as_f64().is_some_and(|v| v > 0.)
    {
        result["command_buffer_kernel_interval_s"] =
            json!([row["kernel_start_s"], row["kernel_end_s"]]);
    }
    for key in [
        "thread_execution_width",
        "max_threads",
        "static_threadgroup_bytes",
        "stage_order",
    ] {
        if let Some(value) = row.get(key) {
            result["pipeline_properties"][key] = value.clone();
        }
    }
    if let Some(bytes) = row.get("requested_bytes") {
        result["requested_command_bandwidth"] = bandwidth(bytes, duration)?;
    }
    metal_pairs(row, row, &mut result);
    if let Some(next) = row.get("additional_encoder") {
        let mut projection = json!({"encoder":next["encoder"],"counter_scope":next["counter_scope"],
            "pipeline_id":next["pipeline_id"],"pipeline":next["pipeline"],
            "thread_execution_width":next["thread_execution_width"],"max_threads":next["max_threads"],
            "static_threadgroup_bytes":next["static_threadgroup_bytes"]});
        metal_pairs(row, next, &mut projection);
        transfer(next, &mut projection)?;
        result["additional_encoder"] = projection;
    }
    Ok(result)
}

fn metal_pairs(row: &Value, encoder: &Value, result: &mut Value) {
    let stages: &[&str] = match encoder["counter_scope"].as_str() {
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
    let available = names;
    let names = row["counter_layout"].as_array().or(available);
    let Some((names, values)) = names.zip(encoder["raw_uint64_samples"].as_array()) else {
        result["counter_status"] = json!("missing dictionary or samples");
        return;
    };
    if names.is_empty() || stages.is_empty() || values.len() != 2 * stages.len() * names.len() {
        result["counter_status"] = json!("unrecognized counter layout");
        return;
    }
    let mut counters = vec![];
    for (stage, block) in stages.iter().zip(values.chunks_exact(2 * names.len())) {
        let (before, after) = block.split_at(names.len());
        for (i, name) in names.iter().enumerate() {
            let valid = available.is_some_and(|set| set.contains(name))
                && [&before[i], &after[i]]
                    .iter()
                    .all(|v| v.as_u64().is_some_and(|n| n != u64::MAX));
            let mut sample =
                json!({"stage":stage,"name":name,"start":before[i],"end":after[i],"valid":valid});
            if valid && row["counter_set"] == "timestamp" && name == "GPUTimestamp" {
                let start = before[i].as_u64().unwrap();
                let end = after[i].as_u64().unwrap();
                if let Some(delta) = end.checked_sub(start) {
                    sample["observed_tick_difference"] = json!(delta);
                    sample["clock"] = json!("Metal GPU timestamp");
                    if let Some(ns) = metal_duration(row, start, end) {
                        sample["estimated_duration_ns"] = json!(ns);
                        sample["method"] = json!(
                            "linear interpolation between paired timestamps, drift unbounded"
                        );
                    } else {
                        sample["reason"] = json!("missing or incompatible clock samples");
                    }
                } else {
                    sample["valid"] = json!(false);
                    sample["reason"] = json!("timestamp order or continuity unknown");
                }
            }
            if valid
                && matches!(
                    row["counter_set"].as_str(),
                    Some("stageutilization" | "statistic")
                )
            {
                if let Some(delta) = after[i]
                    .as_u64()
                    .unwrap()
                    .checked_sub(before[i].as_u64().unwrap())
                {
                    sample["observed_difference"] = json!(delta);
                    sample["unit"] = json!(if row["counter_set"] == "stageutilization" {
                        "cycles"
                    } else {
                        "count"
                    });
                    sample["aggregation"] =
                        json!("end minus start in the same stage, assumes counter continuity");
                } else {
                    sample["reason"] = json!("counter reset or wrap");
                }
            }
            counters.push(sample);
        }
    }
    result["counter_pairs"] = json!(counters);
    result["counter_status"] = json!("stage endpoints, no per-draw attribution");
}

fn cuda(row: &Value) -> Result<Value> {
    let mut result = json!({"scope":"stream","stream_interval_ms":row["value"],"device_work":row["operation"],
        "achieved_occupancy":null,"active_cycles":null});
    ensure!(
        row["value"].as_f64().is_some_and(|v| v >= 0.),
        "invalid stream interval"
    );
    for key in [
        "registers_per_thread",
        "static_shared_bytes",
        "dynamic_shared_bytes",
        "warp_size",
        "sm_count",
        "threads_per_block",
        "max_threads_per_sm",
        "grid",
        "block",
    ] {
        if let Some(value) = row.get(key) {
            result["launch"][key] = value.clone();
        }
    }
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

fn transfer(row: &Value, result: &mut Value) -> Result<()> {
    let elapsed = row["duration_ns"].as_u64();
    let active = row["active_ns"].as_u64();
    if let (Some(t), Some(a)) = (elapsed, active) {
        ensure!(a <= t, "active time exceeds elapsed time");
    }
    for (key, label) in [
        ("requested_bytes", "requested"),
        ("traffic_bytes", "traffic"),
        ("transfer_bytes", "transfer"),
    ] {
        let Some(value) = row.get(key).filter(|v| !v.is_null()) else {
            continue;
        };
        let mut observation = json!({"bytes":value.as_u64().context("invalid byte count")?,
            "boundary":row["boundary"],"elapsed_ns":elapsed,"active_ns":active});
        if row["valid"] == false
            || row["lost"] == true
            || matches!(row["coverage"].as_str(), Some("partial" | "unknown"))
        {
            observation["reason"] = json!("incomplete measurement");
        } else if key == "traffic_bytes" && row["boundary"].is_null() {
            observation["reason"] = json!("missing traffic boundary");
        } else {
            for (duration, kind) in [(elapsed, "elapsed_bandwidth"), (active, "active_bandwidth")] {
                if let Some(duration) = duration {
                    observation[kind] = if u128::from(duration) != (duration as f64) as u128 {
                        json!({"reason":"duration exceeds exact floating precision"})
                    } else {
                        bandwidth(value, duration as f64 / 1e9)?
                    };
                    if key == "transfer_bytes" && kind == "elapsed_bandwidth" {
                        result[kind] = observation[kind].clone();
                    }
                }
            }
        }
        result["memory"][label] = observation;
    }
    for key in [
        "source_memory",
        "destination_memory",
        "direction",
        "resource",
        "resource_generation",
        "residency",
        "allocation_bytes",
        "lifetime",
        "memory_event",
        "declared_resources",
        "storage_mode",
    ] {
        if let Some(value) = row.get(key) {
            result["memory"][key] = value.clone();
        }
    }
    Ok(())
}

fn metric(row: &Value) -> Value {
    let mut output = json!({"metric":row["name"],"value":row["value"],"unit":row["unit"],
        "reported":row["raw"],"scope":row["scope"],"pass":row["pass"],"calculation":row["calculation"],
        "definition":row["definition"],"numerator":row["numerator"],"denominator":row["denominator"],
        "aggregation":row["aggregation"],"formula":row["formula"]});
    if row["kind"] != "ncu.metric" && row["decoder"] != "cupti-12.9-v1" {
        return output;
    }
    let name = row["name"].as_str().unwrap_or_default();
    let unit = row["unit"].as_str().unwrap_or_default();
    let valid = row["value"]
        .as_f64()
        .is_some_and(|v| v >= 0. && v.is_finite())
        && row["valid"] != false
        && row["lost"] != true
        && row["complete"] != false
        && !matches!(row["coverage"].as_str(), Some("partial" | "unknown"));
    let category = match name {
        "sm__warps_active.avg.pct_of_peak_sustained_active" => {
            output["occupancy_definition"] = json!(
                "average resident warps per SM relative to the sustained peak during active cycles"
            );
            output["limiting_resource"] = Value::Null;
            if valid && matches!(unit, "%" | "percent") && row["value"].as_f64().unwrap() <= 100. {
                output["achieved_occupancy_percent"] = row["value"].clone();
            }
            "achieved occupancy"
        }
        "sm__warps_active.avg.per_cycle_active" => "resident warps",
        "sm__cycles_active.avg.pct_of_peak_sustained_elapsed" => "SM activity",
        "gpu__time_duration.sum" => "elapsed duration",
        _ if name.starts_with("smsp__warp_issue_stalled_") => "warp stall",
        _ if name.starts_with("sm__issue_active.") => "issue activity",
        _ if name.starts_with("sm__inst_executed_pipe_") => "pipeline activity",
        _ if name.starts_with("launch__occupancy_limit_") => "launch limit",
        _ if name.starts_with("dram__bytes") => {
            output["boundary"] = json!("DRAM");
            if valid {
                let denominator = match (name, unit) {
                    ("dram__bytes.sum", "byte" | "bytes" | "B") => {
                        output["traffic_bytes"] = row["value"].clone();
                        None
                    }
                    ("dram__bytes.sum.per_cycle_active", "byte/dram_cycle") => {
                        Some("active DRAM cycles")
                    }
                    ("dram__bytes.sum.per_cycle_elapsed", "byte/dram_cycle") => {
                        Some("elapsed DRAM cycles")
                    }
                    ("dram__bytes.sum.per_second", "byte/second") => Some("vendor elapsed seconds"),
                    _ => None,
                };
                if let Some(denominator) = denominator {
                    output["reported_bandwidth"] = json!({"value":row["value"],"unit":unit,
                        "denominator":denominator,"calculation":"opaque vendor calculation"});
                }
            }
            "memory traffic"
        }
        _ if name.starts_with("lts__") => "L2 cache",
        _ if name.starts_with("l1tex__") => "L1 and texture cache",
        _ => "native metric",
    };
    output["category"] = json!(category);
    if let Some((_, aggregation)) = name.split_once('.') {
        output["aggregation"] = json!(aggregation);
    }
    output
}

pub fn project(row: &Value) -> Result<Option<Value>> {
    let mut result = match row["kind"].as_str() {
        Some("ncu.metric" | "gpu.metric") => metric(row),
        Some("event") if row["name"] == "gpu_pass_end" => json!({"scope":"pass",
            "complete":row["complete"],"checks":row["checks"],"dropped":row["dropped"]}),
        Some("nsys.api") => {
            json!({"scope":"host API","api":row["api"],"api_result":row["api_result"],
            "host_call_ns":row["duration_ns"],"device_execution_ns":null,"host_wait_ns":null})
        }
        Some("nsys.kernel") => json!({"scope":"kernel","api":row["api"],
            "correlation_basis":"vendor launch and execution record",
            "host_call_ns":row["host_duration_ns"],"host_interval_ns":[row["host_start_ns"],row["host_end_ns"]],
            "vendor_queue_interval_ns":row["queue_duration_ns"],"wait_cause":null,
            "device_execution_ns":row["duration_ns"],"elapsed_ns":row["total_duration_ns"]}),
        Some("nsys.activity" | "gpu.activity" | "gpu.resource") => {
            let mut output =
                json!({"scope":row["scope"],"name":row["name"],"duration_ns":row["duration_ns"]});
            match row["scope"].as_str() {
                Some("kernel") if row["role"] == "kernel" => {
                    output["device_execution_ns"] = row["duration_ns"].clone();
                    output["wait_cause"] = Value::Null;
                    if let Some((q, s)) =
                        row["queued_ns"].as_u64().zip(row["submitted_ns"].as_u64())
                    {
                        output["driver_queue_ns"] = json!(s.checked_sub(q));
                    }
                    if let Some((s, start)) =
                        row["submitted_ns"].as_u64().zip(row["start_ns"].as_u64())
                    {
                        output["submission_gap_ns"] = json!(start.checked_sub(s));
                    }
                }
                Some("host API") => output["host_call_ns"] = row["duration_ns"].clone(),
                Some("host synchronization") => output["host_wait_ns"] = row["duration_ns"].clone(),
                Some("visible device" | "context" | "configuration" | "selected context") => {
                    for key in [
                        "selected",
                        "device_name",
                        "uuid",
                        "compute_capability",
                        "driver",
                        "runtime",
                        "sm_count",
                        "warp_size",
                        "max_threads_per_sm",
                        "registers_per_sm",
                        "shared_bytes_per_sm",
                        "global_memory_bytes",
                        "nominal_global_bandwidth_kB_per_s",
                        "l2_cache_bytes",
                        "copy_engines",
                        "max_warps_per_sm",
                        "max_blocks_per_sm",
                        "max_registers_per_block",
                        "max_shared_bytes_per_block",
                        "mig_enabled",
                        "gpu_instance",
                        "compute_instance",
                        "mig_uuid",
                        "parent_context",
                        "green_context",
                        "assigned_sm_count",
                        "null_stream",
                        "compute_api",
                        "support",
                        "mode",
                        "range_profiler_enabled",
                        "prepared_groups",
                        "stage_sampling",
                        "draw_sampling",
                        "tile_sampling",
                        "blit_sampling",
                        "dispatch_sampling",
                        "available_counter_sets",
                        "unified_memory",
                    ] {
                        if let Some(value) = row.get(key) {
                            output[key] = value.clone();
                        }
                    }
                }
                _ => {}
            }
            for key in [
                "grid",
                "block",
                "registers_per_thread",
                "static_shared_bytes",
                "dynamic_shared_bytes",
            ] {
                if let Some(value) = row.get(key) {
                    output["launch"][key] = value.clone();
                }
            }
            output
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
    if row["kind"] != "nsys.api" {
        transfer(row, &mut result)?;
    }
    for k in [
        "start_ns",
        "end_ns",
        "clock",
        "epoch",
        "uncertainty_ns",
        "correlation",
        "pass_visibility",
        "valid",
        "coverage",
        "hardware_unit",
        "metric_type",
        "api_domain",
        "api_result",
        "sync_type",
        "cuda_event",
        "event_sync_id",
        "device_timestamp",
        "queued_ns",
        "submitted_ns",
        "completed_ns",
        "device_name",
        "uuid",
        "compute_capability",
        "driver",
        "runtime",
        "available_counter_sets",
        "stage_sampling",
        "tile_sampling",
        "blit_sampling",
        "dispatch_sampling",
        "draw_sampling",
        "selected",
        "os",
        "max_threadgroup_bytes",
        "max_threads_per_threadgroup",
        "sm_count",
        "warp_size",
        "max_threads_per_sm",
        "registers_per_sm",
        "shared_bytes_per_sm",
        "requested_access",
        "table",
        "sample_index",
        "counter_id",
        "dictionary_status",
        "command_buffer_label",
        "encoder_label",
        "counter_layout",
        "lost",
        "reason",
    ] {
        if let Some(value) = row.get(k) {
            result[k] = value.clone();
        }
    }
    Ok(Some(result))
}
