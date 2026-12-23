use crate::{
    select::reference,
    statistics::{integer, number},
    time,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Application boundary IDs only have meaning within the original producer
/// and target lifetime. Worker IDs are evidence, not implicit handoffs.
pub(crate) fn operations(rows: &[&Value]) -> Result<Vec<Value>> {
    let mut boundaries = BTreeMap::<String, [Vec<&Value>; 2]>::new();
    for &row in rows {
        let side = match row["kind"].as_str() {
            Some("start") => 0,
            Some("end") => 1,
            _ => continue,
        };
        let id = &row["operation"];
        ensure!(
            id.as_str().is_some_and(|s| !s.is_empty()) || id.is_u64(),
            "missing operation identity"
        );
        let key = json!([
            row["_recording"],
            row["_source"],
            row["_generation"],
            row["target"],
            row["producer"],
            row["context"],
            row["task"],
            id
        ]);
        boundaries.entry(key.to_string()).or_default()[side].push(row);
    }
    let mut result = vec![];
    for [starts, ends] in boundaries.into_values() {
        let first = starts.first().or_else(|| ends.first()).unwrap();
        let refs = starts
            .iter()
            .chain(&ends)
            .map(|r| reference(r))
            .collect::<Vec<_>>();
        let mut item = json!({"operation":first["operation"],"name":first["name"],"target":first["target"],
            "source":first["_source"],"generation":first["_generation"],"producer":first["producer"],
            "context":first["context"],"task":first["task"],"refs":refs,"duration":null,
            "starts":starts.len(),"ends":ends.len()});
        match (starts.as_slice(), ends.as_slice()) {
            ([], _) | (_, []) => item["status"] = json!("incomplete"),
            ([a], [b]) => {
                item["workers"] = json!([a["worker"], b["worker"]]);
                if a["name"] != b["name"] {
                    item["status"] = json!("conflicting");
                } else {
                    item["status"] = json!("paired");
                    let duration = duration(a, b)?;
                    item.as_object_mut()
                        .unwrap()
                        .extend(duration.as_object().unwrap().clone());
                }
            }
            _ => item["status"] = json!("ambiguous"),
        }
        result.push(item);
    }
    Ok(result)
}

pub(crate) fn duration(a: &Value, b: &Value) -> Result<Value> {
    if !time::same_domain(a, b) || a["reset"] == true || b["reset"] == true {
        return Ok(json!({"reason":"unrelated clocks or epochs"}));
    }
    let Some((lo_start, hi_start)) = time::point_bounds(a)? else {
        return Ok(json!({"reason":"untimed start"}));
    };
    let Some((lo_end, hi_end)) = time::point_bounds(b)? else {
        return Ok(json!({"reason":"untimed end"}));
    };
    let lower = lo_end - hi_start;
    let upper = hi_end - lo_start;
    if upper < 0 {
        return Ok(json!({"reason":"contradictory boundary times","status":"invalid"}));
    }
    let mut result = json!({"duration_bounds":[number(lower.max(0))?,number(upper)?],
        "clock":time::clock(a),"unit":time::tick_unit(a)});
    if lower == upper {
        result["duration"] = number(lower)?;
        result["start"] = number(lo_start)?;
        result["end"] = number(lo_end)?;
    }
    Ok(result)
}

/// Explicit and producer-observed identifiers stay distinguishable. No
/// causal edges are inferred from co-occurrence or time proximity.
pub(crate) fn relations(rows: &[&Value], spec: &Value) -> Result<Vec<Value>> {
    let mut result = vec![];
    let mut remaining = 32usize * 1024 * 1024;
    for row in rows {
        let mut push = |link: Value| -> Result<()> {
            let from = &link["from"];
            let to = &link["to"];
            ensure!(
                !from.is_null() && !to.is_null() && link["type"].is_string(),
                "invalid relation endpoints or type"
            );
            if spec.get("from").is_some_and(|v| v != from)
                || spec.get("to").is_some_and(|v| v != to)
            {
                return Ok(());
            }
            if let Some(node) = spec.get("node")
                && node != from
                && node != to
            {
                return Ok(());
            }
            let edge = json!({"link":link,"origin":reference(row),"target":row["target"],
                "scope":{"recording":row["_recording"],"source":row["_source"],"generation":row["_generation"],"pid":row["pid"],"device":row["device"],
                  "context":row["context"],"producer":row["producer"],"pass":row["pass"],"execution":row["execution"]}});
            remaining = remaining
                .checked_sub(serde_json::to_vec(&edge)?.len())
                .context("too many relations, narrow the query")?;
            result.push(edge);
            Ok(())
        };
        if let Some(links) = row.get("links") {
            for link in links.as_array().context("expected links array")? {
                let mut edge = link.clone();
                ensure!(edge.is_object(), "invalid link");
                if edge.get("authority").is_none() {
                    edge["authority"] = json!("contributed");
                }
                push(edge)?;
            }
        }
        for key in [
            "operation",
            "target",
            "worker",
            "context",
            "task",
            "queue",
            "queue_id",
            "operation_id",
            "command_buffer",
            "encoder",
            "pipeline_id",
            "submission",
            "device",
            "stream",
            "dispatch",
            "correlation",
            "graph",
            "graph_launch",
            "node",
            "resource",
            "registry_id",
            "output",
        ] {
            if let Some(value) = row
                .get(key)
                .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()) || integer(v).is_some())
            {
                push(
                    json!({"from":reference(row),"to":{(key):value},"type":"reported identifier","authority":"observed"}),
                )?;
            }
        }
    }
    Ok(result)
}
