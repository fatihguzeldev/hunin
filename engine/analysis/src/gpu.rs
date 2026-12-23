//! Offline analysis only. Keep vendor observations separate. Correlate
//! explicitly identified producer events within one execution and pass.
mod passes;
mod submissions;
use crate::{relations, select::reference, time};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn identity(row: &Value, key: &str) -> bool {
    let v = &row[key];
    v.is_u64() || v.as_str().is_some_and(|s| !s.is_empty() && s != "unknown")
}

fn owner(row: &Value) -> String {
    json!([
        row["_recording"],
        row["_source"],
        row["_generation"],
        row["_artifact"],
        row["target"],
        row["pid"]
    ])
    .to_string()
}

fn endpoint(row: &Value) -> Option<(&'static str, usize)> {
    match (
        row["kind"].as_str(),
        row["role"].as_str(),
        row["memory_event"].as_str(),
    ) {
        (Some("gpu.resource"), _, Some("allocation")) => Some(("resource_lifetime", 0)),
        (Some("gpu.resource"), _, Some("release")) => Some(("resource_lifetime", 1)),
        (Some("gpu.activity"), Some("submission"), _) => Some(("submission_to_start", 0)),
        (Some("gpu.activity"), Some("execution"), _) => Some(("submission_to_start", 1)),
        _ => None,
    }
}

fn key(row: &Value, relation: &str) -> Option<String> {
    let id = match relation {
        "resource_lifetime"
            if identity(row, "resource") && identity(row, "resource_generation") =>
        {
            json!([row["resource"], row["resource_generation"]])
        }
        "submission_to_start" if identity(row, "correlation") => json!([
            row["correlation"],
            row["stream"],
            row["queue"],
            row["queue_id"],
            row["operation_id"],
            row["graph"],
            row["graph_launch"],
            row["node"]
        ]),
        _ => return None,
    };
    if (row["replay"] == true && (!identity(row, "execution") || !identity(row, "pass")))
        || !identity(row, "target")
        || !identity(row, "device")
        || !identity(row, "context")
    {
        return None;
    }
    Some(
        json!([
            row["_recording"],
            row["_source"],
            row["_generation"],
            row["_artifact"],
            row["target"],
            row["pid"],
            row["device"],
            row["context"],
            row["execution"],
            row["pass"],
            row["replay"],
            id
        ])
        .to_string(),
    )
}

pub(super) fn analyze(rows: &[&Value], result: &mut Value) -> Result<Vec<Value>> {
    let mut projected = vec![];
    let mut inputs = vec![];
    let mut groups = BTreeMap::<(&str, String), [Vec<(usize, &Value)>; 2]>::new();
    let mut remaining = 64usize * 1024 * 1024;
    for &raw in rows {
        let Some(calculation) = hunin_native_formats::gpu::project(raw)? else {
            continue;
        };
        let mut event = json!({"input":reference(raw),"result":calculation});
        for k in [
            "kind",
            "name",
            "decoder",
            "graph_exec",
            "nodes",
            "graph_launch_correlation",
            "runtime_correlation",
            "pass_count",
            "program_sha256",
            "replay_key",
            "target",
            "pid",
            "worker",
            "device",
            "registry_id",
            "driver",
            "context",
            "green_context",
            "stream",
            "queue",
            "queue_id",
            "operation_id",
            "pipeline_id",
            "role",
            "operation",
            "dispatch",
            "command_buffer",
            "encoder",
            "kernel",
            "pipeline",
            "range",
            "pass",
            "pass_order",
            "execution",
            "replay",
            "workload_state",
            "checks",
            "correlation",
            "graph",
            "graph_launch",
            "node",
            "original_node",
            "dependencies",
            "links",
            "resource",
            "resource_generation",
        ] {
            if let Some(value) = raw.get(k) {
                event[k] = value.clone();
            }
        }
        if let Some((relation, side)) = endpoint(raw) {
            if let Some(key) = key(raw, relation) {
                groups.entry((relation, key)).or_default()[side].push((projected.len(), raw));
            } else {
                event[relation] = json!({"status":"insufficient identity"});
            }
        }
        remaining = remaining
            .checked_sub(serde_json::to_vec(&event)?.len())
            .context("GPU attribution exceeds limit, narrow the selection")?;
        inputs.push(raw);
        projected.push(event);
    }
    for ((relation, _), [starts, ends]) in groups {
        let link = match (starts.as_slice(), ends.as_slice()) {
            ([], _) | (_, []) => json!({"status":"incomplete"}),
            ([(_, a)], [(_, b)]) => {
                let mut pair = json!({"status":"paired","authority":"producer identifiers","start":reference(a),"end":reference(b)});
                if time::clock(a).is_null()
                    || [a, b]
                        .iter()
                        .any(|r| r["valid"] == false || r["lost"] == true)
                {
                    pair["reason"] = json!("clock or measurement unavailable");
                } else {
                    pair.as_object_mut()
                        .unwrap()
                        .extend(relations::duration(a, b)?.as_object().unwrap().clone());
                }
                if relation == "submission_to_start" {
                    pair["wait_cause"] = Value::Null;
                }
                pair
            }
            _ => json!({"status":"ambiguous","starts":starts.len(),"ends":ends.len()}),
        };
        for (index, _) in starts.iter().chain(&ends) {
            projected[*index][relation] = link.clone();
        }
    }
    submissions::connect(&inputs, &mut projected);
    passes::reconcile(&inputs, result)?;
    result["calculation_scope"] = json!(
        "one execution and pass at a time. explicit pass membership does not combine timelines"
    );
    ensure!(!projected.is_empty(), "no supported GPU observations");
    Ok(projected)
}
