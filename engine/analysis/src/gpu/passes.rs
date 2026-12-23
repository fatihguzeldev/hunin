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
            row["valid"] != false && row["lost"] != true && row["complete"] != false,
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
        passes.push(
            json!({"pass":n,"execution":summary["execution"],"summary":reference(summary),
            "inputs":rows.into_iter().map(reference).collect::<Vec<_>>()}),
        );
    }
    Ok(
        json!({"status":if count==1 {"single pass"} else {"assembled from multiple executions"},
        "passes":passes,"execution_count":count,"independent_trials_added":0,
        "scope":"producer-declared state and matching checks, cache equivalence unknown. no simultaneous sampling implied"}),
    )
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
