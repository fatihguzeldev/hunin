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

fn scope(row: &Value) -> Value {
    json!({"recording":row["_recording"],"source":row["_source"],"generation":row["_generation"],
        "artifact":row["_artifact"],"target":row["target"],"pid":row["pid"],"device":row["device"],
        "context":row["context"],"producer":row["producer"],"pass":row["pass"],"execution":row["execution"],
        "replay":row["replay"]})
}

// Two distinct destinations can be intentional fan-out. Only reports claiming
// the same immutable link id within one producer lifetime can contradict.
fn claim(scope: &Value, link: &Value) -> Option<String> {
    let id = link.get("id")?;
    (id.as_str().is_some_and(|s| !s.is_empty()) || id.is_u64())
        .then(|| json!([scope, id]).to_string())
}

pub(crate) fn relations(rows: &[&Value], spec: &Value, result: &mut Value) -> Result<Vec<Value>> {
    ensure!(
        spec.get("relation_scope").is_none_or(Value::is_object),
        "expected a complete relationship scope"
    );
    let mut edges = vec![];
    let mut remaining = 32usize * 1024 * 1024;
    let mut claims = BTreeMap::new();
    let mut candidates = std::collections::BTreeSet::new();
    let mut work = spec["max_work"].as_u64().unwrap_or(500_000).min(500_000);
    for row in rows {
        let scope = scope(row);
        if spec.get("relation_scope").is_some_and(|v| v != &scope) {
            continue;
        }
        let mut push = |link: Value, basis: &str| -> Result<()> {
            work = work
                .checked_sub(1)
                .context("relation work limit exceeded, narrow the input")?;
            let from = &link["from"];
            let to = &link["to"];
            ensure!(
                !from.is_null()
                    && !to.is_null()
                    && link["type"].as_str().is_some_and(|s| !s.is_empty()),
                "invalid relation endpoints or type"
            );
            let identity = claim(&scope, &link);
            if let Some(id) = identity.as_ref() {
                let fact = json!([from, to, link["type"]]);
                remaining = remaining
                    .checked_sub(id.len() + serde_json::to_vec(&fact)?.len())
                    .context("relation identity limit exceeded, narrow the query")?;
                let entry = claims
                    .entry(id.clone())
                    .or_insert_with(|| (fact.clone(), false));
                entry.1 |= entry.0 != fact;
            }
            if spec.get("from").is_some_and(|v| v != from)
                || spec.get("to").is_some_and(|v| v != to)
                || spec.get("node").is_some_and(|v| v != from && v != to)
            {
                return Ok(());
            }
            let edge = json!({"link":link,"origin":reference(row),"target":row["target"],
                "scope":scope,"basis":basis});
            remaining = remaining
                .checked_sub(serde_json::to_vec(&edge)?.len())
                .context("too many relations, narrow the query")?;
            candidates.insert(scope.to_string());
            edges.push((identity, edge));
            Ok(())
        };
        if let Some(links) = row.get("links") {
            for link in links.as_array().context("expected links array")? {
                let mut edge = link.clone();
                ensure!(edge.is_object(), "invalid link");
                if edge.get("authority").is_none() {
                    edge["authority"] = json!("contributed");
                }
                let basis = if edge["authority"] == "derived" {
                    "reported inference"
                } else {
                    "reported link"
                };
                push(edge, basis)?;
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
            "function",
            "location",
            "script_id",
            "code_id",
            "module_id",
        ] {
            if let Some(value) = row.get(key).filter(|v| {
                v.as_str().is_some_and(|s| !s.is_empty())
                    || integer(v).is_some()
                    || v.as_object().is_some_and(|o| !o.is_empty())
            }) {
                push(
                    json!({"from":reference(row),"to":{(key):value},"type":"reported identifier","authority":"observed"}),
                    "reported identifier",
                )?;
            }
        }
    }
    let mut disputed = 0;
    let edges = edges
        .into_iter()
        .map(|(id, mut edge)| {
            if id.is_some_and(|id| claims[&id].1) {
                edge["conflicting"] = json!(true);
                disputed += 1;
            }
            edge
        })
        .collect::<Vec<_>>();
    let status = if edges.is_empty() {
        "no matching link in selected evidence"
    } else if disputed > 0 {
        "conflicting reports"
    } else if candidates.len() > 1
        && ["from", "to", "node"]
            .iter()
            .any(|key| spec.get(*key).is_some())
    {
        "multiple candidate scopes"
    } else {
        "reported"
    };
    result["relations"] = json!({"status":status,"scopes":candidates.len(),"conflicting_reports":disputed,
        "authority":"link authority describes the producer's report. shared labels alone cannot establish identity"});
    Ok(edges)
}

/// Compare one explicit, timed span with the visible evidence in its clock.
/// This calculation never emits an attribution or transfers resource costs.
pub(crate) fn overlap(rows: &[&Value], spec: &Value, result: &mut Value) -> Result<Vec<Value>> {
    let id = spec["anchor"]
        .as_str()
        .context("overlap requires a published _row as anchor")?;
    let mut matches = rows.iter().copied().filter(|row| row["_row"] == id);
    let anchor = matches.next().context("anchor missing from selection")?;
    ensure!(matches.next().is_none(), "ambiguous anchor");
    let (start, end) = time::span(anchor)?.context("anchor needs both endpoints")?;
    ensure!(
        start < end
            && time::point_bounds(anchor)? == Some((start, start))
            && anchor.get("end_bounds").is_none(),
        "anchor must be a nonempty span with precise boundaries"
    );
    let mut output = vec![];
    let mut unrelated = 0;
    let mut unknown = 0;
    let mut disjoint = 0;
    let mut definite = 0;
    let mut possible = 0;
    for &row in rows {
        if std::ptr::eq(row, anchor) {
            continue;
        }
        if !time::has_timestamp(row) {
            unknown += 1;
            continue;
        }
        if !time::same_domain(anchor, row) {
            unrelated += 1;
            continue;
        }
        if row.get("end_bounds").is_some()
            || row["kind"] == "span" && row["end"].is_null() && row["end_ns"].is_null()
        {
            unknown += 1;
            continue;
        }
        let bounds = time::point_bounds(row)?.context("missing time bounds")?;
        let status = match time::contains(row, (start, end), false)? {
            Some(false) => {
                disjoint += 1;
                continue;
            }
            Some(true) => {
                definite += 1;
                "definite"
            }
            None if row.get("end").is_none()
                && row.get("end_ns").is_none()
                && row["kind"] != "span" =>
            {
                possible += 1;
                "possible"
            }
            None => {
                unknown += 1;
                continue;
            }
        };
        let mut item = json!({"origin":reference(row),"basis":"temporal overlap","status":status,
            "bounds":[number(bounds.0)?,number(bounds.1)?]});
        if let Some((a, b)) = time::span(row)?
            && a < b
        {
            item["intersection"] = json!([number(a.max(start))?, number(b.min(end))?]);
        }
        output.push(item);
    }
    result["overlap"] = json!({"anchor":reference(anchor),"interval":[number(start)?,number(end)?],
        "clock":time::clock(anchor),"unit":time::tick_unit(anchor),"definite":definite,
        "possible":possible,"unknown":unknown,"unrelated":unrelated,"disjoint":disjoint,
        "basis":"timing alone does not establish attribution"});
    Ok(output)
}
