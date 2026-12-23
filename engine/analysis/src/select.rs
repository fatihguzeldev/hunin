use super::{statistics::order, time};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub fn field<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    v.get(path).or_else(|| {
        path.split('.').try_fold(v, |item, name| {
            if item.is_array() {
                item.get(name.parse::<usize>().ok()?)
            } else {
                item.get(name)
            }
        })
    })
}

pub(crate) fn unit<'a>(row: &'a Value, path: &str) -> Option<&'a Value> {
    field(&row["units"], path)
        .or_else(|| row["fields"].get(path)?.get("unit"))
        .or_else(|| row.get("unit"))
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
        "index",
        "event_id",
    ] {
        if let Some(value) = row.get(name) {
            result[name] = value.clone();
        }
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
    count: usize,
    nulls: usize,
}

pub(crate) fn discover(rows: &[&Value]) -> Result<Vec<Value>> {
    fn visit(
        row: &Value,
        object: &Value,
        path: &str,
        columns: &mut BTreeMap<FieldKey, Column>,
    ) -> Result<()> {
        if let Some(obj) = object.as_object() {
            for (k, v) in obj {
                let name = if path.is_empty() {
                    k.to_string()
                } else {
                    format!("{path}.{k}")
                };
                ensure!(
                    columns.len() < 100_000 && name.len() < 4096,
                    "field discovery limit reached"
                );
                let key = (
                    row["_source"].to_string(),
                    name.clone(),
                    unit(row, &name).unwrap_or(&Value::Null).to_string(),
                );
                let column = columns.entry(key).or_default();
                column.count += 1;
                column.nulls += usize::from(v.is_null());
                column.kinds.insert(data_type(v));
                visit(row, v, &name, columns)?;
            }
        }
        Ok(())
    }
    let mut columns = BTreeMap::new();
    for row in rows {
        visit(row, row, "", &mut columns)?
    }
    columns
        .into_iter()
        .map(|((source, path, unit), c)| {
            Ok(
                json!({"source":serde_json::from_str::<Value>(&source)?,"path":path,"types":c.kinds,
            "unit":serde_json::from_str::<Value>(&unit)?,"present":c.count,"null":c.nulls}),
            )
        })
        .collect()
}

fn criterion(row: &Value, path: &str, expected: &Value) -> Result<Option<bool>> {
    let found = field(row, path);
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
        let next = if k == "and" || k == "or" {
            let mut sub = Some(k == "and");
            for part in v
                .as_array()
                .context("compound predicate requires an array")?
            {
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

fn validate_where(rows: &[Value], condition: &Value) -> Result<()> {
    for (key, value) in condition.as_object().context("expected predicate object")? {
        if matches!(key.as_str(), "or" | "and") {
            for sub in value.as_array().context("expected predicate array")? {
                validate_where(rows, sub)?
            }
        } else {
            ensure!(
                rows.iter().any(|r| field(r, key).is_some()
                    || r["units"].get(key).is_some()
                    || r["fields"].get(key).is_some()),
                "unsupported field {key}"
            );
        }
    }
    Ok(())
}

pub(crate) fn frame_matches(frame: &Value, needle: &Value) -> bool {
    frame == needle
        || (needle.get("id").is_some_and(|id| !id.is_null())
            && ["id", "build", "mapping", "generation"]
                .iter()
                .all(|k| needle[*k] == frame[*k]))
        || (!needle.is_null()
            && (frame.get("name") == Some(needle) || frame.get("id") == Some(needle)))
}

fn stack_filter(row: &Value, spec: &Value) -> Result<Option<bool>> {
    if !["leaf", "anywhere", "path"]
        .iter()
        .any(|k| spec.get(k).is_some())
    {
        return Ok(Some(true));
    }
    let Some(stack) = row["stack"].as_array() else {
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

pub(crate) fn select<'a>(rows: &'a [Value], spec: &Value) -> Result<Selection<'a>> {
    let interval = time::bounds(spec)?;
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
    let mut stacks = false;
    for row in rows {
        let mut keep = match test {
            Some(test) => predicate(row, test)?,
            None => Some(true),
        };
        if keep != Some(false) {
            let stack = stack_filter(row, spec)?;
            stacks |= stack.is_some();
            keep = both(keep, stack);
            if let Some(range) = interval {
                timed |= time::tick(row)?.is_some() || row.get("time_bounds").is_some();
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

pub(crate) fn events<'a>(rows: &[&'a Value]) -> (Vec<&'a Value>, Vec<Value>) {
    let mut known = BTreeMap::<String, &Value>::new();
    let mut unique = vec![];
    let mut conflicts = vec![];
    for &row in rows {
        let origin = if let Some(id) = row.get("_origin").filter(|id| !id.is_null()) {
            id.to_string()
        } else if row.get("event_id").is_some()
            && !row["_source"].is_null()
            && !row["_generation"].is_null()
        {
            json!([row["_source"], row["_generation"], row["event_id"]]).to_string()
        } else {
            if row["overlap"] == "unknown" {
                conflicts.push(json!({"reason":"uncertain overlap","row":reference(row)}));
            }
            unique.push(row);
            continue;
        };
        if let Some(previous) = known.get(&origin) {
            let payload = |r: &Value| {
                let mut v = r.clone();
                if let Some(obj) = v.as_object_mut() {
                    obj.retain(|key, _| !key.starts_with('_') && key != "event_id");
                }
                v
            };
            if payload(previous) != payload(row) {
                conflicts.push(json!({"reason":"conflicting reports","rows":[previous,row]}));
            }
        } else {
            known.insert(origin, row);
            unique.push(row);
        }
    }
    (unique, conflicts)
}
