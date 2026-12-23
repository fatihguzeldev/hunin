use super::{
    select::{frame_matches, reference},
    statistics::{add, order},
    time,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn weight(row: &Value, measure: &mut Option<String>) -> Result<(Value, String)> {
    let mut values = vec![];
    if let Some(weights) = row["weights"].as_array() {
        for w in weights {
            let name = w["type"].as_str().context("missing weight type")?;
            let unit = w["unit"].as_str().context("missing weight unit")?;
            values.push((format!("{name}/{unit}"), unit, &w["value"]));
        }
    } else {
        let name = row["name"].as_str().unwrap_or("samples");
        let unit = row["unit"].as_str().unwrap_or("count");
        values.push((
            format!("{name}/{unit}"),
            unit,
            row.get("value").unwrap_or(&row["weight"]),
        ));
    }
    values.retain(|(ty, _, _)| measure.as_ref().is_none_or(|m| ty == m));
    ensure!(
        values.len() == 1,
        "missing or ambiguous weight, choose a unique type/unit"
    );
    let (ty, unit, value) = values.pop().unwrap();
    *measure = Some(ty);
    ensure!(
        value.is_number() && !order(value, &json!(0)).is_lt(),
        "nonnegative stack weight required"
    );
    Ok((value.clone(), unit.to_string()))
}

// A provider's function ID is local to its code and loading context.
// Locations inside the same function may vary from sample to sample. A
// DWARF DIE names the resolved inline instance more precisely than the
// containing dynamic symbol, and is meaningful only in its debug file.
pub(crate) fn identity(frame: &Value) -> String {
    let debug = frame["debug_sha256"].is_string() && frame["debug_die"].is_u64();
    if !debug && frame["id"].is_null() {
        return frame.to_string();
    }
    let mut key = serde_json::Map::new();
    for name in [
        "build",
        "arch",
        "mapping",
        "mapping_generation",
        "generation",
        "module",
        "image_sha256",
        "module_pdb",
        "pdb_sha256",
        "loader",
        "descriptor",
        "script_hash",
        "engine_sha256",
        "execution_context",
        "debug_sha256",
        "name",
        "reported_name",
        if debug { "debug_die" } else { "id" },
    ] {
        if let Some(v) = frame.get(name).filter(|v| !v.is_null()) {
            key.insert(name.into(), v.clone());
        }
    }
    Value::Object(key).to_string()
}

fn unresolved(frame: &Value) -> bool {
    frame.is_null()
        || frame == ""
        || (frame.is_object() && frame["name"].as_str().is_none_or(str::is_empty))
}

fn profile(row: &Value) -> [&Value; 4] {
    [
        if row["_origin"].is_null() || row["_generation"].is_null() {
            &row["_recording"]
        } else {
            &Value::Null
        },
        &row["_source"],
        &row["_generation"],
        &row["_artifact"],
    ]
}

// The index borrows the already-authorized view before applying the user's
// interval. Identical dictionary IDs in independent exports never alias.
type StackKey<'a> = [&'a str; 5];
#[derive(Default)]
pub(crate) struct Definitions<'a> {
    stacks: BTreeMap<StackKey<'a>, &'a [Value]>,
    rows: &'a [Value],
}

impl<'a> Definitions<'a> {
    fn key(row: &'a Value) -> Option<StackKey<'a>> {
        if row["kind"] != "instruments.event" {
            return None;
        }
        let id = row["stack_ref"].as_str()?;
        // Inspect has exactly one input document. A stored observation
        // must prove every part of its provenance, including after masking.
        if ["_recording", "_source", "_artifact", "_generation"]
            .iter()
            .all(|k| row.get(k).is_none())
        {
            return Some(["", "", "", "", id]);
        }
        Some([
            row["_recording"].as_str()?,
            row["_source"].as_str()?,
            row["_artifact"].as_str()?,
            row["_generation"].as_str()?,
            id,
        ])
    }
    pub fn index(rows: &'a [Value]) -> Result<Self> {
        let mut definitions = BTreeMap::new();
        for row in rows {
            if let Some(key) = Self::key(row)
                && let Some(stack) = row["stack"].as_array()
            {
                ensure!(
                    definitions.insert(key, stack.as_slice()).is_none(),
                    "ambiguous stack definition"
                );
            }
        }
        Ok(Self {
            stacks: definitions,
            rows,
        })
    }
    pub fn get(&self, row: &'a Value) -> Option<&'a [Value]> {
        row["stack"]
            .as_array()
            .map(Vec::as_slice)
            .or_else(|| self.stacks.get(&Self::key(row)?).copied())
    }

    // A discarded snapshot has no leaf to match. Check same-profile notices
    // before frame filters, and keep a witness for any unweighted loss.
    fn unweighted_loss(&self, first: &Value, interval: Option<(i128, i128)>) -> Option<&Value> {
        for row in self.rows {
            let dropped =
                (row["lost"] == true || row["loss_unknown"] == true) && self.get(row).is_none();
            let missed = row["sampling_missed_intervals"]
                .as_u64()
                .is_some_and(|n| n > 0);
            if !dropped && !missed {
                continue;
            }
            let scope = profile(row);
            if scope.iter().any(|k| !k.is_null()) && scope != profile(first) {
                continue;
            }
            if let Some((start, end)) = interval {
                if time::has_timestamp(row) && !time::same_domain(first, row) {
                    continue;
                }
                // Missed intervals are cumulative. A later successful read
                // can still report the last gap from before the selection.
                let gap = &row["sampling_last_gap"];
                if missed
                    && let (Some(after), Some(before)) =
                        (gap["after_ns"].as_u64(), gap["before_ns"].as_u64())
                    && after < before
                {
                    if i128::from(after) < end && i128::from(before) > start {
                        return Some(row);
                    }
                    if !dropped {
                        continue;
                    }
                }
                if matches!(time::contains(row, (start, end), false), Ok(Some(false))) {
                    continue;
                }
            }
            return Some(row);
        }
        None
    }
}

pub(crate) fn analyze<'a>(
    rows: &[&'a Value],
    rejected: &[&'a Value],
    spec: &Value,
    output: &mut Value,
    definitions: &Definitions<'a>,
) -> Result<Vec<Value>> {
    let op = spec["op"].as_str().context("missing operation")?;
    let mut measure = spec
        .get("measure")
        .map(|v| v.as_str().context("expected type/unit").map(String::from))
        .transpose()?;
    let mut unit = None;
    let mut result = BTreeMap::<Vec<String>, Value>::new();
    let mut total = json!(0);
    let mut missing = json!(0);
    let mut lost = json!(0);
    let mut first_stack = None;
    let mut truncated = json!(0);
    let mut filtered = json!(0);
    let mut budget = 128usize * 1024 * 1024;
    let mut count = 0;
    let mut edge_focus = None;
    for row in rows {
        let Some(stack) = definitions.get(row) else {
            ensure!(
                row["kind"] != "instruments.event" || row.get("stack_ref").is_none(),
                "stack definition unavailable in this view"
            );
            continue;
        };
        ensure!(
            profile(first_stack.get_or_insert(*row)) == profile(row),
            "select one profile or source before combining stack weights"
        );
        let (value, units) = weight(row, &mut measure)?;
        unit = Some(units);
        count += 1;
        total = add(&total, &value)?;
        if stack.last().is_none_or(unresolved) {
            missing = add(&missing, &value)?
        }
        if row["lost"] == true {
            lost = add(&lost, &value)?
        }
        if row["truncated"] == true {
            truncated = add(&truncated, &value)?
        }
        if matches!(op, "callers" | "callees") {
            let needle = spec.get("frame").context("choose a frame for edge costs")?;
            for frame in stack.iter().filter(|f| frame_matches(f, needle)) {
                let key = identity(frame);
                ensure!(
                    edge_focus.get_or_insert_with(|| key.clone()) == &key,
                    "ambiguous frame, choose the complete frame from ranking for edge costs"
                );
            }
        }
        let self_key = if op == "ranking" {
            stack.last().map(identity)
        } else {
            None
        };
        let mut seen = BTreeSet::new();
        let mut path = vec![];
        let mut prefix = vec![];
        let mut cost = 0;
        let mut source = reference(row);
        for (i, frame) in stack.iter().enumerate() {
            let key = identity(frame);
            let leaf = if let Some(last) = &self_key {
                last == &key
            } else {
                i + 1 == stack.len()
            };
            cost += key.len() + serde_json::to_vec(frame)?.len() + 8;
            let identity = match op {
                "ranking" => {
                    if unresolved(frame) || !seen.insert(key.clone()) {
                        continue;
                    }
                    vec![key]
                }
                "paths" => {
                    path.push(key);
                    budget = budget
                        .checked_sub(cost)
                        .context("path expansion limit exceeded, narrow the selection")?;
                    path.clone()
                }
                "callers" | "callees" => {
                    let needle = spec.get("frame").context("choose a frame for edge costs")?;
                    let neighbor = if op == "callers" {
                        stack.get(i + 1)
                    } else {
                        i.checked_sub(1).and_then(|n| stack.get(n))
                    };
                    if !neighbor.is_some_and(|v| frame_matches(v, needle)) {
                        continue;
                    }
                    vec![key]
                }
                _ => bail!("unsupported stack operation"),
            };
            source["position"] = json!(if leaf { stack.len() - 1 } else { i });
            budget = budget
                .checked_sub(serde_json::to_vec(&source)?.len() + key_cost(frame)?)
                .context("stack result exceeds limit")?;
            let entry = result
                .entry(identity)
                .or_insert_with(|| json!({"frame":frame,"self":0,"inclusive":0,"refs":[]}));
            if op == "paths" {
                prefix.push(entry["frame"].clone());
                if entry.get("stack").is_none() {
                    entry["stack"] = Value::Array(prefix.clone());
                }
            }
            entry["inclusive"] = add(&entry["inclusive"], &value)?;
            if leaf && !unresolved(frame) {
                entry["self"] = add(&entry["self"], &value)?
            }
            entry["refs"].as_array_mut().unwrap().push(source.clone());
        }
    }
    let mut unknown_filter = false;
    for row in rejected.iter().filter(|row| definitions.get(row).is_some()) {
        if let Ok((value, u)) = weight(row, &mut measure) {
            unit = Some(u);
            filtered = add(&filtered, &value)?;
        } else {
            unknown_filter = true
        }
    }
    ensure!(unit.is_some(), "no usable stacks or measure");
    output["measure"] = json!(measure);
    output["unit"] = json!(unit);
    output["total"] = total;
    output["samples"] = json!(count);
    output["unresolved"] = missing;
    if let Some(first) = first_stack
        && let Some(row) = definitions.unweighted_loss(first, time::bounds(spec)?)
    {
        output["lost"] = Value::Null;
        output["known_lost_weight"] = lost;
        output["loss_ref"] = reference(row);
        output["loss_reason"] = json!("source reported a gap without a measured loss weight");
    } else {
        output["lost"] = lost;
    }
    output["truncated_weight"] = truncated;
    output["filtered_weight"] = if unknown_filter {
        Value::Null
    } else {
        filtered
    };
    output["coverage"] = json!("observed weights only");
    let mut rows = result.into_values().collect::<Vec<_>>();
    if op != "paths" {
        rows.sort_by(|a, b| order(&b["inclusive"], &a["inclusive"]))
    }
    Ok(rows)
}

fn key_cost(frame: &Value) -> Result<usize> {
    Ok(serde_json::to_vec(frame)?.len() + 64)
}
