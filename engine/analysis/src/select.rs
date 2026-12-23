use super::{statistics::order, time};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Literal keys take precedence at each level, including native dictionaries
/// such as units["queue.delay"]. Arrays use their zero-based indexes.
pub fn field<'a>(mut item: &'a Value, mut path: &str) -> Option<&'a Value> {
    loop {
        if let Some(found) = item.get(path) {
            return Some(found);
        }
        let split = if item.is_array() {
            path.find('.').unwrap_or(path.len())
        } else {
            // A declaration such as fields["value.bytes"] may itself
            // have children. Honor the longest literal prefix.
            path.rmatch_indices('.')
                .find(|(offset, _)| item.get(&path[..*offset]).is_some())?
                .0
        };
        item = if item.is_array() {
            item.get(path[..split].parse::<usize>().ok()?)?
        } else {
            item.get(&path[..split])?
        };
        if split == path.len() {
            return Some(item);
        }
        path = &path[split + 1..];
    }
}

pub fn unit<'a>(row: &'a Value, path: &str) -> Option<&'a Value> {
    field(&row["units"], path)
        .or_else(|| row["fields"].get(path)?.get("unit"))
        .or_else(|| {
            (path == "value" || path == "weight" && row.get("value").is_none())
                .then(|| row.get("unit"))
                .flatten()
        })
        .filter(|v| !v.is_null())
}

pub(crate) fn reference(row: &Value) -> Value {
    let mut result = json!({});
    for name in [
        "_row",
        "_origin",
        "_recording",
        "_revision",
        "_source",
        "_artifact",
        "_generation",
        "_delivery",
        "_index",
        "index",
        "event_id",
    ] {
        if let Some(value) = row.get(name) {
            result[name] = value.clone();
        }
    }
    if !row["producer"].is_null() {
        result["producer"] = row["producer"].clone();
    } else if row["scope"] == "browser_document" {
        result["scope"] = row["scope"].clone();
        result["context"] = row["context"].clone();
    }
    result
}

fn data_type(v: &Value) -> &'static str {
    match v {
        Value::String(_) => "string",
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

type FieldKey = (String, String, String);
#[derive(Default)]
struct Column {
    kinds: BTreeSet<&'static str>,
    meanings: BTreeSet<String>,
    declarations: BTreeSet<String>,
    count: usize,
    nulls: usize,
}

pub(crate) fn discover(rows: &[&Value]) -> Result<Vec<Value>> {
    fn visit(
        row: &Value,
        instance: &str,
        object: &Value,
        path: &str,
        columns: &mut BTreeMap<FieldKey, Column>,
    ) -> Result<()> {
        if let Some(obj) = object.as_object() {
            for (k, v) in obj {
                // The delivery envelope is exposed on references. Including it
                // as producer data changes the field inventory after import.
                if path.is_empty() && k.starts_with('_') {
                    continue;
                }
                let name = if path.is_empty() {
                    k.to_string()
                } else {
                    format!("{path}.{k}")
                };
                ensure!(
                    columns.len() < 100_000 && name.len() < 4096,
                    "field discovery limit reached"
                );
                ensure!(
                    field(row, &name).is_some_and(|actual| std::ptr::eq(actual, v)),
                    "ambiguous dotted field {name}, inspect the raw observation"
                );
                let key = (
                    instance.to_owned(),
                    name.clone(),
                    unit(row, &name).unwrap_or(&Value::Null).to_string(),
                );
                let column = columns.entry(key).or_default();
                column.count += 1;
                column.nulls += usize::from(v.is_null());
                column.kinds.insert(data_type(v));
                visit(row, instance, v, &name, columns)?;
            }
        }
        Ok(())
    }
    let mut columns = BTreeMap::new();
    let mut totals = BTreeMap::<String, usize>::new();
    for row in rows {
        let source = json!([row["_recording"], row["_source"], row["_generation"]]).to_string();
        visit(row, &source, row, "", &mut columns)?;
        *totals.entry(source.clone()).or_default() += 1;
        for key in ["units", "fields"] {
            if let Some(declared) = row[key].as_object() {
                for (name, declaration) in declared {
                    let meaning = declaration.get("meaning").and_then(Value::as_str);
                    if key == "fields" || field(row, name).is_none() {
                        ensure!(
                            columns.len() < 100_000 && name.len() < 4096,
                            "field discovery limit reached"
                        );
                        let column = columns
                            .entry((
                                source.clone(),
                                name.clone(),
                                unit(row, name).unwrap_or(&Value::Null).to_string(),
                            ))
                            .or_default();
                        if key == "fields" {
                            column.declarations.insert(declaration.to_string());
                        }
                        if let Some(meaning) = meaning {
                            column.meanings.insert(meaning.to_owned());
                        }
                    }
                }
            }
        }
    }
    let mut present = BTreeMap::<(String, String), usize>::new();
    for ((source, path, _), column) in &columns {
        *present.entry((source.clone(), path.clone())).or_default() += column.count;
    }
    columns
        .into_iter()
        .map(|((source, path, unit), c)| {
            let n=totals[&source];
            let absent=n.checked_sub(present[&(source.clone(),path.clone())]).context("ambiguous field")?;
            let [recording,source,generation]:[Value;3]=serde_json::from_str(&source)?;
            let declarations=c.declarations.iter().map(|s| serde_json::from_str::<Value>(s)).collect::<serde_json::Result<Vec<_>>>()?;
            Ok(
                json!({"recording":recording,"source":source,"generation":generation,"declarations":declarations,"path":path,"types":c.kinds,"source_rows":n,"absent":absent,
            "unit":serde_json::from_str::<Value>(&unit)?,"meanings":c.meanings,"present":c.count,"null":c.nulls}),
            )
        })
        .collect()
}

fn criterion(row: &Value, path: &str, expected: &Value) -> Result<Option<bool>> {
    let clock = (path == "clock_id" && time::has_timestamp(row)).then(|| time::clock(row));
    let found = clock.as_ref().or_else(|| field(row, path));
    if let Some(options) = expected.as_array() {
        let mut answer = Some(false);
        for option in options {
            answer = either(answer, criterion(row, path, option)?)
        }
        return Ok(answer);
    }
    if let Some(test) = expected.as_object() {
        ensure!(!test.is_empty(), "empty predicate on {path}");
        let mut result = Some(true);
        for (op, right) in test {
            let answer = match op.as_str() {
                "present" => {
                    Some(found.is_some() == right.as_bool().context("present requires a boolean")?)
                }
                "null" => Some(
                    found.is_some_and(|v| v.is_null())
                        == right.as_bool().context("null requires a boolean")?,
                ),
                "eq" if right.is_object() || right.is_array() => {
                    found.filter(|v| !v.is_null()).map(|v| v == right)
                }
                "eq" => criterion(row, path, right)?,
                "unit" => {
                    if found.is_some() {
                        ensure!(unit(row, path) == Some(right), "unit conflict for {path}")
                    }
                    Some(true)
                }
                "min" | "max" | "gt" | "lt" | "gte" | "lte" => {
                    ensure!(right.is_number(), "numeric bound expected for {path}");
                    found.filter(|v| v.is_number()).map(|v| {
                        let cmp = order(v, right);
                        match op.as_str() {
                            "min" | "gte" => !cmp.is_lt(),
                            "max" | "lte" => !cmp.is_gt(),
                            "gt" => cmp.is_gt(),
                            _ => cmp.is_lt(),
                        }
                    })
                }
                "contains" => found
                    .and_then(|v| v.as_array())
                    .map(|values| values.contains(right)),
                _ => bail!("unsupported predicate {op} on {path}"),
            };
            result = both(result, answer);
        }
        return Ok(result);
    }
    if expected.is_null() {
        return Ok(Some(found.is_some_and(Value::is_null)));
    }
    Ok(found.filter(|v| !v.is_null()).map(|v| {
        if v.is_number() && expected.is_number() {
            order(v, expected).is_eq()
        } else {
            v == expected
        }
    }))
}

fn both(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    if a == Some(false) || b == Some(false) {
        Some(false)
    } else {
        a.and(b)
    }
}
fn either(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    if a == Some(true) || b == Some(true) {
        Some(true)
    } else {
        a.and(b)
    }
}

fn predicate(row: &Value, test: &Value) -> Result<Option<bool>> {
    let mut result = Some(true);
    for (k, v) in test.as_object().context("where must be an object")? {
        if result == Some(false) {
            break;
        }
        let next = if k == "and" || k == "or" {
            let mut sub = Some(k == "and");
            for part in v
                .as_array()
                .context("compound predicate requires an array")?
            {
                if sub == Some(k == "or") {
                    break;
                }
                let p = predicate(row, part)?;
                sub = if k == "and" {
                    both(sub, p)
                } else {
                    either(sub, p)
                };
            }
            sub
        } else {
            criterion(row, k, v)?
        };
        result = both(result, next);
    }
    Ok(result)
}

pub(crate) fn declared(row: &Value, key: &str) -> bool {
    field(row, key).is_some()
        || field(&row["units"], key).is_some()
        || row["fields"].get(key).is_some()
}

fn validate_where(rows: &[Value], condition: &Value) -> Result<()> {
    for (key, value) in condition.as_object().context("expected predicate object")? {
        if matches!(key.as_str(), "or" | "and") {
            for sub in value.as_array().context("expected predicate array")? {
                validate_where(rows, sub)?
            }
        } else {
            criterion(&Value::Null, key, value)?;
            ensure!(
                rows.iter()
                    .any(|r| declared(r, key) || key == "clock_id" && time::has_timestamp(r)),
                "unsupported field {key}"
            );
        }
    }
    Ok(())
}

pub(crate) fn frame_matches(frame: &Value, needle: &Value) -> bool {
    frame == needle
        || (needle.is_object()
            && (!needle["id"].is_null() || needle["debug_die"].is_u64())
            && super::stacks::identity(needle) == super::stacks::identity(frame))
        || (!needle.is_null()
            && (frame.get("name") == Some(needle) || frame.get("id") == Some(needle)))
}

fn stack_filter<'a>(
    row: &'a Value,
    spec: &Value,
    defs: &super::stacks::Definitions<'a>,
) -> Result<Option<bool>> {
    if !["leaf", "anywhere", "path"]
        .iter()
        .any(|k| spec.get(k).is_some())
    {
        return Ok(Some(true));
    }
    let Some(stack) = defs.get(row) else {
        return Ok(None);
    };
    if let Some(v) = spec.get("leaf")
        && !stack.last().is_some_and(|f| frame_matches(f, v))
    {
        return Ok(Some(false));
    }
    if let Some(v) = spec.get("anywhere")
        && !stack.iter().any(|f| frame_matches(f, v))
    {
        return Ok(Some(false));
    }
    if let Some(v) = spec.get("path") {
        let path = v.as_array().context("path must be a root-first array")?;
        if stack.len() < path.len() || !stack.iter().zip(path).all(|(f, n)| frame_matches(f, n)) {
            return Ok(Some(false));
        }
    }
    Ok(Some(true))
}

pub(crate) struct Selection<'a> {
    pub rows: Vec<&'a Value>,
    pub rejected: Vec<&'a Value>,
    pub unknown: usize,
}

pub(crate) fn select<'a>(
    rows: &'a [Value],
    spec: &Value,
    defs: &super::stacks::Definitions<'a>,
) -> Result<Selection<'a>> {
    let interval = time::bounds(spec)?;
    let track = spec.get("track");
    if let Some(track) = track {
        super::timeline::validate(track)?;
    }
    let test = spec.get("where");
    if let Some(v) = test {
        validate_where(rows, v)?
    }
    let mut selected = Selection {
        rows: vec![],
        rejected: vec![],
        unknown: 0,
    };
    let mut timed = false;
    let mut domain = None;
    let mut stacks = false;
    for row in rows {
        if track.is_some_and(|track| !super::timeline::matches(row, track)) {
            selected.rejected.push(row);
            continue;
        }
        let mut keep = match test {
            Some(test) => predicate(row, test)?,
            None => Some(true),
        };
        if keep != Some(false) {
            let stack = stack_filter(row, spec, defs)?;
            stacks |= stack.is_some();
            keep = both(keep, stack);
            if let Some(range) = interval {
                let has_time = time::has_timestamp(row);
                timed |= has_time;
                if has_time && range.0 != range.1 && keep == Some(true) {
                    ensure!(
                        time::same_domain(domain.get_or_insert(row), row),
                        "select one clock and epoch for an interval"
                    );
                }
                keep = both(keep, time::contains(row, range, spec["contained"] == true)?);
            }
        }
        match keep {
            Some(true) => selected.rows.push(row),
            Some(false) => selected.rejected.push(row),
            None => selected.unknown += 1,
        }
    }
    ensure!(
        selected.unknown == 0 || timed || interval.is_none(),
        "interval unsupported for untimed evidence"
    );
    ensure!(
        selected.unknown == 0
            || stacks
            || !["leaf", "anywhere", "path"]
                .iter()
                .any(|k| spec.get(k).is_some()),
        "no stack evidence"
    );
    Ok(selected)
}

pub(crate) fn producer(row: &Value) -> &Value {
    if row["producer"].is_null() && row["scope"] == "browser_document" {
        &row["context"]
    } else {
        &row["producer"]
    }
}

fn origin(row: &Value) -> Option<String> {
    if let Some(id) = row.get("_origin").filter(|v| !v.is_null()) {
        Some(id.to_string())
    } else if !row["event_id"].is_null()
        && !row["_source"].is_null()
        && !row["_generation"].is_null()
    {
        Some(
            json!([
                row["_source"],
                row["_generation"],
                producer(row),
                row["event_id"]
            ])
            .to_string(),
        )
    } else {
        None
    }
}

fn payload(row: &Value) -> impl Iterator<Item = (&String, &Value)> {
    row.as_object().into_iter().flatten().filter(|(key, _)| {
        !key.starts_with('_') && !matches!(key.as_str(), "event_id" | "producer")
    })
}

/// Compare producer data after establishing shared event identity.
pub fn same_report(a: &Value, b: &Value) -> bool {
    producer(a) == producer(b) && payload(a).eq(payload(b))
}

// A shared generation links recordings, but does not turn consecutive
// batches within one recording into overlapping windows. An explicit shared
// session can span separate deliveries even in a single recording.
#[derive(Eq, Hash, PartialEq)]
struct Window<'a> {
    source: &'a Value,
    producer: &'a Value,
    session: bool,
    id: &'a Value,
}

fn windows(row: &Value) -> impl Iterator<Item = Window<'_>> {
    [("session", true), ("_generation", false)]
        .into_iter()
        .filter_map(move |(key, session)| {
            let id = row.get(key).filter(|v| !v.is_null())?;
            Some(Window {
                source: &row["_source"],
                producer: producer(row),
                session,
                id,
            })
        })
}

fn reported_delivery(row: &Value) -> &Value {
    row["_portable_origin"]
        .get("reported_delivery")
        .unwrap_or(&row["_delivery"])
}

/// Select event identities first. A predicate on a conflicting value may
/// select just one report, but cannot settle the value of the event.
pub(crate) fn events<'a>(
    selected: &[&'a Value],
    all: &[Value],
    mut budget: usize,
) -> Result<(Vec<&'a Value>, Vec<Value>)> {
    let mut known = BTreeMap::new();
    let mut unique = vec![];
    let mut conflicts = vec![];
    let mut anonymous = HashMap::new();
    for &row in selected {
        if row["overlap"] == "unknown" {
            let report = json!({"reason":"uncertain overlap","row":reference(row)});
            budget = budget
                .checked_sub(serde_json::to_vec(&report)?.len())
                .context("conflict detail exceeds limit")?;
            conflicts.push(report);
        }
        if let Some(id) = origin(row) {
            let std::collections::btree_map::Entry::Vacant(slot) = known.entry(id) else {
                continue;
            };
            slot.insert(row);
        } else {
            for scope in windows(row) {
                anonymous.entry(scope).or_insert(row);
            }
        }
        unique.push(row);
    }
    // Match against all selected reports, including identified events. A
    // known ID on just one side cannot prove disjointness in either order.
    if !anonymous.is_empty() {
        for &row in selected {
            let mut overlap = None;
            for scope in windows(row) {
                if let Some(&other) = anonymous.get(&scope)
                    && (other["_recording"] != row["_recording"]
                        || scope.session && reported_delivery(other) != reported_delivery(row))
                {
                    anonymous.remove(&scope);
                    overlap.get_or_insert(other);
                }
            }
            if let Some(other) = overlap {
                let report = json!({"reason":"uncertain overlap","row":reference(row),"other":reference(other)});
                budget = budget
                    .checked_sub(serde_json::to_vec(&report)?.len())
                    .context("conflict detail exceeds limit")?;
                conflicts.push(report);
            }
        }
    }
    if !known.is_empty() {
        for row in &unique {
            if let Some(alias) = row["_portable_origin"].get("possible_local_origin")
                && let Some(local) = known.get(&alias.to_string())
            {
                let report = json!({"reason":"possible overlap with imported event","row":reference(row),"other":reference(local)});
                budget = budget
                    .checked_sub(serde_json::to_vec(&report)?.len())
                    .context("conflict detail exceeds limit")?;
                conflicts.push(report);
            }
        }
        for row in all {
            let Some(previous) = origin(row).and_then(|id| known.get(&id).copied()) else {
                continue;
            };
            if !std::ptr::eq(previous, row) && !same_report(previous, row) {
                budget = budget
                    .checked_sub(
                        serde_json::to_vec(previous)?.len() + serde_json::to_vec(row)?.len() + 64,
                    )
                    .context("conflict detail exceeds limit, narrow the selection")?;
                conflicts.push(json!({"reason":"conflicting reports","rows":[previous,row]}));
            }
        }
    }
    Ok((unique, conflicts))
}

/// A second copy of a selected event can fail a predicate on the local
/// delivery or recording. Its weight is already in the selected population.
pub(crate) fn filtered_stacks<'a>(
    selected: &[&Value],
    rejected: impl Iterator<Item = &'a Value>,
    all: &[Value],
    budget: usize,
) -> Result<Vec<&'a Value>> {
    let counted = selected
        .iter()
        .filter_map(|r| origin(r))
        .collect::<BTreeSet<_>>();
    let rest = rejected
        .filter(|r| origin(r).is_none_or(|key| !counted.contains(&key)))
        .collect::<Vec<_>>();
    let (unique, conflicts) = events(&rest, all, budget)?;
    ensure!(
        conflicts.is_empty(),
        "uncertain overlap or conflicting reports among filtered samples"
    );
    Ok(unique)
}
