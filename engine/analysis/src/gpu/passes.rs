//! Relate only explicit, checked passes. A vendor-combined report has neither
//! an independently observed pass order nor an execution identity.
use super::{identity, owner, reference};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn dimensions(row: &Value) -> Value {
    let mut attachments = row["color_attachments"].clone();
    // Fresh render targets are expected on replay. Keep their descriptors.
    for attachment in attachments.as_array_mut().into_iter().flatten() {
        if let Some(fields) = attachment.as_object_mut() {
            fields.remove("resource");
        }
    }
    json!([
        row["program_sha256"],
        row["decoder"],
        row["scope"],
        row["workload_state"],
        row["device"],
        row["context"],
        row["queue_id"],
        row["pipeline_id"],
        row["counter_scope"],
        row["range"],
        row["grid"],
        row["block"],
        row["requested_bytes"],
        row["declared_draws"],
        attachments,
        row["tile_width"],
        row["tile_height"],
        row["additional_encoder"]["requested_bytes"],
        row["additional_encoder"]["pipeline_id"]
    ])
}

fn match_passes(
    members: &[&Value],
    summaries: &BTreeMap<(String, u64), Option<&Value>>,
) -> Result<Value> {
    let first = members[0];
    let count = first["pass_count"]
        .as_u64()
        .filter(|n| (1..=32).contains(n))
        .context("unverified pass count")?;
    ensure!(
        identity(first, "program_sha256")
            && identity(first, "device")
            && identity(first, "context")
            && first["workload_state"].is_object()
            && !first["workload_state"]["input"].is_null()
            && !first["workload_state"]["state"].is_null(),
        "missing build, device, inputs or workload state"
    );
    for key in ["grid", "block"] {
        let shape = first.get(key).unwrap_or(&first["workload_state"][key]);
        ensure!(
            shape.as_array().is_some_and(
                |v| v.len() == 3 && v.iter().all(|n| n.as_u64().is_some_and(|n| n > 0))
            ),
            "missing launch dimensions"
        );
    }
    let baseline = dimensions(first);
    let mut grouped = BTreeMap::<u64, Vec<&Value>>::new();
    for &row in members {
        let pass = row["pass"].as_u64().context("missing pass")?;
        ensure!(
            row["pass_count"] == count
                && pass < count
                && row["pass_order"] == pass
                && row["replay"] == (pass != 0)
                && identity(row, "execution"),
            "inconsistent pass identity or order"
        );
        ensure!(
            dimensions(row) == baseline,
            "build, workload state, launch or device changed"
        );
        ensure!(
            row["valid"] != false
                && row["lost"] != true
                && row["complete"] != false
                && !matches!(row["coverage"].as_str(), Some("partial" | "unknown")),
            "incomplete pass measurements"
        );
        grouped.entry(pass).or_default().push(row);
    }
    ensure!(grouped.len() == count as usize, "missing selected pass");
    let mut executions = BTreeSet::new();
    let mut checks = None;
    let mut passes = vec![];
    let scope = owner(first);
    for (n, rows) in grouped {
        let summary = summaries
            .get(&(scope.clone(), n))
            .copied()
            .flatten()
            .context("missing or ambiguous pass output checks")?;
        ensure!(
            summary["complete"] == true
                && summary["checks"]["all_elements"] == true
                && summary["dropped"].as_u64().unwrap_or(0) == 0
                && summary["program_sha256"] == first["program_sha256"]
                && summary["pass_count"] == count
                && summary["pass_order"] == n
                && summary["replay"] == (n != 0),
            "unverified, incomplete or lossy pass"
        );
        ensure!(
            executions.insert(summary["execution"].to_string()),
            "reused execution identity"
        );
        ensure!(
            *checks.get_or_insert(&summary["checks"]) == &summary["checks"],
            "output checks changed"
        );
        let mut metrics = BTreeSet::new();
        for &row in &rows {
            ensure!(
                row["execution"] == summary["execution"]
                    && row.get("checks").is_none_or(|v| v == &summary["checks"]),
                "execution or output check mismatch"
            );
            ensure!(
                metrics.insert(row["name"].to_string()),
                "duplicate observation within pass"
            );
        }
        let mut pass = json!({"pass":n,"execution":summary["execution"],"summary":reference(summary),
            "inputs":rows.iter().copied().map(reference).collect::<Vec<_>>()});
        if let Some(memory) = range_memory(&rows) {
            pass["range_memory"] = memory;
        }
        passes.push(pass);
    }
    Ok(
        json!({"status":if count==1 {"single pass"} else {"assembled from multiple executions"},
        "passes":passes,"execution_count":count,"independent_trials_added":0,
        "scope":"producer-declared state and matching checks, cache equivalence unknown. no simultaneous sampling implied"}),
    )
}

// These inputs must come from a single CUPTI user range and execution.
// CUDA stream events include a peer wait and cannot time the profiler range.
fn range_memory(rows: &[&Value]) -> Option<Value> {
    let first = rows.first()?;
    if first["decoder"] != "cupti-12.9-v1"
        || first["scope"] != "range"
        || !identity(first, "range")
        || rows.iter().any(|r| r["kind"] != "gpu.metric")
    {
        return None;
    }
    let measured = |name: &str, unit: &str| {
        let row = rows
            .iter()
            .copied()
            .find(|r| r["name"] == name && r["unit"] == unit)?;
        // CUPTI returns binary64. Do not silently round oversized integer inputs.
        let value = row["value"]
            .as_f64()
            .filter(|v| (0.0..9_007_199_254_740_992.).contains(v))?;
        Some((value, row))
    };
    let (traffic, dram) = measured("dram__bytes.sum", "byte")?;
    let mut memory = json!({"scope":"CUPTI user range","range":first["range"],
        "dram_bytes":dram["value"],"dram_input":reference(dram)});
    if let Some(requested) = first["requested_bytes"].as_u64().filter(|n| *n < (1 << 53)) {
        memory["requested_bytes"] = json!(requested);
        let ratio = requested as f64 / traffic;
        if ratio.is_finite() {
            memory["requested_per_dram_byte"] = json!(ratio);
            memory["interpretation"] = json!(
                "logical bytes requested divided by DRAM bytes. cache reuse can give a ratio above one"
            );
        }
    }
    if let Some((ns, duration)) = measured("gpu__time_duration.sum", "nanosecond")
        && ns > 0.
    {
        let rate = traffic * 1e9 / ns;
        if rate.is_finite() {
            memory["elapsed_bandwidth"] = json!({"nanoseconds":duration["value"],
                "duration_input":reference(duration),"bytes_per_second":rate,
                "formula":"dram__bytes.sum * 1e9 / gpu__time_duration.sum","arithmetic":"binary64"});
        }
    }
    Some(memory)
}

pub(super) fn reconcile(rows: &[&Value], result: &mut Value) -> Result<()> {
    let mut summaries = BTreeMap::new();
    let mut members = BTreeMap::<(String, String), Vec<&Value>>::new();
    for &row in rows {
        if !identity(row, "target") || !identity(row, "pid") {
            continue;
        }
        if row["kind"] == "event"
            && row["name"] == "gpu_pass_end"
            && let Some(n) = row["pass"].as_u64()
        {
            summaries
                .entry((owner(row), n))
                .and_modify(|v| *v = None)
                .or_insert(Some(row));
        }
        if identity(row, "replay_key")
            && (row["kind"] == "gpu.metric" || row["name"] == "gpu_execution")
        {
            members
                .entry((owner(row), row["replay_key"].to_string()))
                .or_default()
                .push(row);
        }
    }
    let mut groups = vec![];
    let mut budget = 8usize << 20;
    for rows in members.values() {
        let mut group = match_passes(rows, &summaries)
            .unwrap_or_else(|e| json!({"status":"withheld","reason":e.to_string()}));
        group["replay_key"] = rows[0]["replay_key"].clone();
        group["first_input"] = reference(rows[0]);
        budget = budget
            .checked_sub(serde_json::to_vec(&group)?.len())
            .context("GPU pass membership exceeds limit")?;
        groups.push(group);
    }
    if !groups.is_empty() {
        result["pass_membership"] = json!(groups);
    }
    Ok(())
}
