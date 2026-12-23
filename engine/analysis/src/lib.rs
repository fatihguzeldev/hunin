//! Calculations over an already authorized, immutable population.
//! Publication, view identity and continuation authorization stay with the caller.
use hunin_browser_formats as browser;
mod gpu;
mod history;
pub use history::{applicability, relevance};
mod relations;
mod select;
mod stacks;
mod statistics;
mod time;
mod timeline;
use anyhow::{Context, Result, bail, ensure};
pub use hunin_native_formats::symbols::symbolize;
use select::reference;
pub use select::{field, same_report, unit};
use serde_json::{Value, json};
pub use statistics::{deterioration, difference, distribution, finite, numeric};
use statistics::{order, sum};
use std::collections::BTreeMap;
pub use time::{check_retained_history, point_bounds};

pub fn decode(format: &str, bytes: &[u8]) -> Result<Vec<Value>> {
    decode_bound(format, bytes, None)
}

pub fn decode_bound(format: &str, bytes: &[u8], bindings: Option<&Value>) -> Result<Vec<Value>> {
    let limit = if format == "instruments-xml" { 64 } else { 32 };
    ensure!(
        bytes.len() <= limit * 1024 * 1024,
        "input exceeds {limit} MiB decoding limit"
    );
    let mut rows = match format {
        #[cfg(windows)]
        "windows-etl" => hunin_native_formats::windows::etl(bytes, bindings)?,
        #[cfg(not(windows))]
        "windows-etl" => {
            bail!("ETL conversion requires Windows. Recorded observations remain portable")
        }
        "instruments-toc" => hunin_native_formats::instruments::contents(bytes)?,
        "jfr-configuration" => hunin_managed_formats::configuration(bytes)?,
        "instruments-xml" => hunin_native_formats::instruments::decode(bytes)?,
        "metal-xml" => hunin_native_formats::metal::decode(bytes, bindings)?,
        "ncu-csv" => hunin_native_formats::ncu(bytes)?,
        "nsys-csv" => hunin_native_formats::nsys(bytes)?,
        "macos-sample" => hunin_native_formats::dwarf::sample(bytes, bindings)?,
        "cprofile" => hunin_managed_formats::cprofile(bytes)?,
        "jfr-metadata" => hunin_managed_formats::metadata(bytes)?,
        "jfr-json" => hunin_managed_formats::jfr(bytes)?,
        "eventpipe-json" => hunin_managed_formats::eventpipe(bytes)?,
        "chromium-trace" => browser::chromium(bytes)?,
        "firefox-profiler" => browser::firefox(bytes)?,
        "elf-debug" | "macho-debug" | "pdb" => {
            hunin_native_formats::symbols::inspect(format, bytes)?
        }
        "pprof" => hunin_pprof::decode(bytes)?,
        "cpuprofile" => hunin_cpuprofile::decode_bound(bytes, bindings)?,
        "bun-sampling" => hunin_cpuprofile::sampling(bytes, bindings)?,
        "json" => match serde_json::from_slice(bytes)? {
            Value::Array(values) => values,
            value => vec![value],
        },
        "jsonl" => std::str::from_utf8(bytes)?
            .lines()
            .filter(|s| !s.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<serde_json::Result<Vec<Value>>>()?,
        _ => bail!("unsupported profile format {format}"),
    };
    if matches!(format, "chromium-trace" | "firefox-profiler")
        && let Some(script) = bindings
    {
        let scripts = script
            .as_array()
            .context("expected browser script bindings")?;
        ensure!(scripts.len() <= 2, "too many browser scripts");
        for binding in scripts {
            browser::bind_script(&mut rows, binding)?;
        }
    }
    ensure!(
        rows.len() <= 500_000,
        "observation count exceeds decoding limit"
    );
    ensure!(
        rows.iter().all(|row| row
            .as_object()
            .is_some_and(|obj| obj.keys().all(|key| !key.starts_with('_')))),
        "expected objects without reserved metadata"
    );
    Ok(rows)
}

fn validate_unit<'a>(
    rows: &[&'a Value],
    key: &str,
    requested: Option<&'a Value>,
) -> Result<Option<&'a Value>> {
    let mut seen = requested;
    let mut unlabelled = false;
    let mut meaning = None;
    for row in rows.iter().filter(|r| select::declared(r, key)) {
        if let Some(declared) = row["fields"][key]["meaning"].as_str() {
            ensure!(
                meaning.is_none_or(|s| s == declared),
                "meaning conflict for {key}, narrow the source instance"
            );
            meaning = Some(declared);
        }
        if let Some(unit) = unit(row, key) {
            ensure!(
                seen.is_none_or(|v| v == unit),
                "unit conflict for {key}, narrow the source"
            );
            ensure!(
                !unlabelled && unit.as_str().is_some_and(|u| !u.is_empty()),
                "missing or invalid unit for {key}"
            );
            seen = Some(unit);
        } else {
            unlabelled = true;
            ensure!(seen.is_none(), "missing unit for {key}")
        }
    }
    Ok(seen)
}

/// A declared count and its control must agree. Preserve a conflict as an
/// unknown amount so a later projection cannot erase the contradiction.
pub fn completed_work(row: &Value) -> Option<&Value> {
    match (
        row.get("completed_work"),
        field(row, "controls.completed_work"),
    ) {
        (Some(a), Some(b)) if a != b => Some(&Value::Null),
        (direct, control) => direct.or(control),
    }
}

pub fn non_additive(row: &Value) -> bool {
    row["additive"] == false
        || matches!(row["quantity"].as_str(), Some("cumulative" | "gauge"))
        || matches!(row["kind"].as_str(), Some("gauge" | "counter"))
}

fn check_sum(rows: &[&Value], key: &str) -> Result<()> {
    if rows.len() > 1 {
        ensure!(
            !rows.iter().any(|r| r["fields"][key]["additive"] == false),
            "non-additive field {key}, inspect individually or use a distribution"
        );
    }
    Ok(())
}

fn reduce<'a>(
    rows: &[&'a Value],
    spec: &Value,
    op: &str,
    membership_known: bool,
    history: &mut time::History<'a>,
) -> Result<Value> {
    let key = spec["field"].as_str().unwrap_or("value");
    let mut result =
        json!({"refs":rows.iter().map(|r|reference(r)).collect::<Vec<_>>(),"count":rows.len()});
    if op == "occupancy" {
        result
            .as_object_mut()
            .unwrap()
            .extend(time::occupancy(rows, spec)?.as_object().unwrap().clone());
        return Ok(result);
    }
    let unit = validate_unit(rows, key, spec.get("unit"))?;
    result["unit"] = json!(unit);
    result["field"] = json!(key);
    let values = rows
        .iter()
        .filter_map(|r| field(r, key))
        .filter(|v| !v.is_null())
        .cloned()
        .collect::<Vec<_>>();
    result["missing"] = json!(rows.len() - values.len());
    if !rows.is_empty() && rows.iter().all(|r| !select::declared(r, key)) {
        bail!("unsupported field {key}")
    }
    if !matches!(op, "ratio" | "share" | "rate")
        && let Some(work) = rows.iter().find_map(|row| completed_work(row))
    {
        result["completed_work"] = if rows.iter().all(|row| completed_work(row) == Some(work)) {
            work.clone()
        } else {
            Value::Null
        };
    }
    if let Some(first) = rows.first() {
        for k in [
            "name",
            "scope",
            "method",
            "boundary",
            "population",
            "role",
            "quantity",
            "mapping",
            "pass",
            "execution",
            "replay",
            "weighting",
            "scale",
        ] {
            ensure!(
                rows.iter().all(|r| r[k] == first[k]),
                "incompatible {k}, narrow or group the selection"
            );
            if let Some(meaning) = first.get(k) {
                result[k] = meaning.clone();
            }
        }
    }
    if matches!(op, "change" | "rate") {
        result.as_object_mut().unwrap().extend(
            time::change(rows, spec, key, history)?
                .as_object()
                .unwrap()
                .clone(),
        );
        return Ok(result);
    }
    if op == "value" {
        ensure!(values.len() <= 1, "choose a single value or a reduction");
        result["value"] = values.first().cloned().unwrap_or(Value::Null);
        return Ok(result);
    }
    ensure!(
        values.iter().all(Value::is_number),
        "expected numeric {key}"
    );
    if !values.is_empty()
        && rows.iter().any(|r| {
            r["coverage"] == "partial" || r["coverage"] == "unknown" || r["valid"] == false
        })
    {
        result["reason"] = json!("population coverage incomplete");
        result["observed"] = json!(values);
        return Ok(result);
    }
    let paired = matches!(op, "ratio" | "share") && spec.get("counter").is_some();
    if matches!(op, "total" | "ratio" | "share") && !paired {
        check_sum(rows, key)?;
        ensure!(
            !rows.iter().any(|r| non_additive(r)),
            "quantity has no additive projection, select change, rate, or a distribution"
        );
    }
    match op {
        "total" => {
            result["value"] = sum(&values)?;
            result["total"] = result["value"].clone();
            if result["value"].is_f64() {
                result["sum_method"] = json!(statistics::FLOAT_SUM);
            }
        }
        "distribution" => {
            let incomplete = if !membership_known {
                Some("indeterminate sample membership")
            } else if values.len() != rows.len() {
                Some("missing sample values")
            } else if rows.iter().any(|r| {
                r["complete"] == false
                    || r["lost"] == true
                    || r["dropped"].as_u64().is_some_and(|n| n > 0)
            }) {
                Some("incomplete sample collection")
            } else {
                None
            };
            let summary = statistics::describe(&values, spec, incomplete)?;
            result
                .as_object_mut()
                .unwrap()
                .extend(summary.as_object().unwrap().clone());
        }
        "weighted_mean" => {
            let weight = spec["weight_field"]
                .as_str()
                .context("choose a weight field")?;
            check_sum(rows, weight)?;
            let units = validate_unit(rows, weight, None)?.context("missing weight unit")?;
            let weights = rows
                .iter()
                .map(|r| field(r, weight).cloned().context("missing weight"))
                .collect::<Result<Vec<_>>>()?;
            ensure!(
                values.len() == weights.len(),
                "missing weighted observation"
            );
            let weight_sum = sum(&weights)?;
            ensure!(numeric(&weight_sum)? > 0., "expected a positive weight sum");
            let numerator =
                statistics::compensated(values.iter().zip(&weights).map(|(value, w)| {
                    let w = numeric(w)?;
                    ensure!(w >= 0., "negative weight");
                    let x = numeric(value)?;
                    let product = x * w;
                    ensure!(
                        product != 0. || x == 0. || w == 0.,
                        "weight product underflow"
                    );
                    Ok(product)
                }))?;
            result["sum_method"] = json!(statistics::FLOAT_SUM);
            result["weights"] = json!(weights);
            result["weight_unit"] = units.clone();
            result["weight_sum"] = weight_sum.clone();
            result["value"] = finite(numerator / numeric(&weight_sum)?)?;
        }
        "ratio" | "share" => {
            let divisor = spec["denominator"]
                .as_str()
                .context("denominator field required")?;
            if !paired {
                check_sum(rows, divisor)?;
            }
            let denom_unit = validate_unit(rows, divisor, None)?;
            result["numerator_unit"] = json!(unit);
            result["denominator_unit"] = json!(denom_unit);
            result["unit"] = match (unit, denom_unit) {
                (Some(x), Some(y)) if x == y => json!("1"),
                (Some(x), Some(y)) => {
                    json!(format!("{}/{}", x.as_str().unwrap(), y.as_str().unwrap()))
                }
                _ => Value::Null,
            };
            if op == "share" {
                ensure!(
                    spec["subset"] == true && unit.is_some() && unit == denom_unit,
                    "share requires compatible subset evidence"
                )
            }
            let subset =
                |x: &Value, y: &Value| !order(x, &json!(0)).is_lt() && !order(x, y).is_gt();
            let (a, b) = if paired {
                ensure!(
                    !rows
                        .iter()
                        .any(|r| r["kind"] == "gauge" || r["quantity"] == "gauge"),
                    "cannot treat a gauge as a counter"
                );
                let mut difference = |field: &str, definition: &Value| {
                    time::change(
                        rows,
                        &json!({"op":"change","counter":definition}),
                        field,
                        history,
                    )
                };
                // Each counter has its own modulus, overflow evidence and
                // continuity. Neither can inherit the other's wrap count.
                result["numerator_change"] = difference(key, &spec["counter"])?;
                result["denominator_change"] = difference(divisor, &spec["denominator_counter"])?;
                let a = result["numerator_change"]["change"].clone();
                let b = result["denominator_change"]["change"].clone();
                if op == "share" && a.is_number() && b.is_number() {
                    ensure!(subset(&a, &b), "impossible subset");
                }
                (a, b)
            } else {
                let denom = rows
                    .iter()
                    .map(|r| field(r, divisor).context("missing denominator").cloned())
                    .collect::<Result<Vec<_>>>()?;
                ensure!(values.len() == denom.len(), "mismatched ratio population");
                ensure!(
                    denom.iter().all(Value::is_number),
                    "non-numeric denominator"
                );
                if op == "share" {
                    ensure!(
                        values.iter().zip(&denom).all(|(x, y)| subset(x, y)),
                        "impossible subset"
                    );
                }
                let a = sum(&values)?;
                let b = sum(&denom)?;
                if a.is_f64() || b.is_f64() {
                    result["sum_method"] = json!(statistics::FLOAT_SUM);
                }
                (a, b)
            };
            result["numerator"] = a.clone();
            result["denominator"] = b.clone();
            if paired && (a.is_null() || b.is_null()) {
                result["reason"] = json!("counter change unavailable");
            } else if !b.is_null() && numeric(&b)? != 0. {
                let n = numeric(&a)?;
                let quotient = n / numeric(&b)?;
                ensure!(quotient != 0. || n == 0., "ratio underflow");
                result["value"] = finite(quotient)?;
                result["division_method"] = json!("binary64 quotient, no rounding error bound");
            } else {
                result["reason"] = json!("zero or missing denominator");
            }
        }
        _ => bail!("unsupported operation {op}"),
    }
    Ok(result)
}

// A count must still fit when spelling out every member would exceed the
// response limit. Saved answers retain every reference or fail as a whole.
fn count(rows: &[&Value], group: Option<Value>, inline: Option<usize>) -> Result<Value> {
    let mut result = json!({"count":rows.len(),"value":rows.len(),"refs":[]});
    if let Some(group) = group {
        result["group"] = group;
    }
    let mut remaining = if let Some(limit) = inline {
        result["omitted_count"] = json!(rows.len());
        limit
            .min(64 * 1024)
            .saturating_sub(serde_json::to_vec(&result)?.len() + 1)
    } else {
        usize::MAX
    };
    let mut refs = vec![];
    for row in rows {
        let entry = reference(row);
        if inline.is_some() {
            let Some(left) = remaining.checked_sub(serde_json::to_vec(&entry)?.len() + 1) else {
                break;
            };
            remaining = left;
        }
        refs.push(entry);
    }
    if refs.len() == rows.len() {
        result.as_object_mut().unwrap().remove("omitted_count");
    } else {
        result["omitted_count"] = json!(rows.len() - refs.len());
    }
    result["refs"] = Value::Array(refs);
    Ok(result)
}

fn grouped<'a>(
    rows: &[&'a Value],
    spec: &Value,
    op: &str,
    membership_known: bool,
    mut history: time::History<'a>,
    inline: Option<usize>,
) -> Result<Vec<Value>> {
    let mut summarize = |items: &[&'a Value], group: Option<Value>| -> Result<Value> {
        if op == "count" {
            return count(items, group, inline);
        }
        let mut result = reduce(items, spec, op, membership_known, &mut history)?;
        if let Some(group) = group {
            result["group"] = group;
        }
        Ok(result)
    };
    let Some(group) = spec.get("group_by") else {
        return Ok(vec![summarize(rows, None)?]);
    };
    let keys = if let Some(key) = group.as_str() {
        vec![key]
    } else {
        group
            .as_array()
            .context("expected group field")?
            .iter()
            .map(|v| v.as_str().context("invalid group field"))
            .collect::<Result<Vec<_>>>()?
    };
    ensure!(!keys.is_empty(), "empty group_by");
    let mut by_source = BTreeMap::<String, Vec<&Value>>::new();
    // Validate units inside exactly the source dimensions the caller split.
    let split = ["_recording", "_source", "_generation"]
        .into_iter()
        .filter(|key| keys.contains(key))
        .collect::<Vec<_>>();
    if !split.is_empty() {
        for &row in rows {
            let id = serde_json::to_string(&split.iter().map(|&k| &row[k]).collect::<Vec<_>>())?;
            by_source.entry(id).or_default().push(row);
        }
    }
    for &key in &keys {
        ensure!(
            rows.is_empty() || rows.iter().any(|r| select::declared(r, key)),
            "unsupported grouping field {key}"
        );
        if by_source.is_empty() {
            validate_unit(rows, key, None)?;
        } else {
            for source in by_source.values() {
                validate_unit(source, key, None)?;
            }
        }
    }
    let mut groups = BTreeMap::<String, (Value, Vec<&Value>)>::new();
    if let Some(requested) = spec.get("groups") {
        for group in requested.as_array().context("expected groups")? {
            let group = if keys.len() == 1 {
                json!({(keys[0]):group})
            } else {
                group.clone()
            };
            groups.insert(group.to_string(), (group, vec![]));
        }
    }
    for &row in rows {
        let mut key = json!({});
        for &k in &keys {
            if let Some(v) = field(row, k) {
                key[k] = v.clone()
            }
        }
        groups
            .entry(key.to_string())
            .or_insert_with(|| (key, vec![]))
            .1
            .push(row);
    }
    let mut output = vec![];
    for (group, items) in groups.into_values() {
        if op == "references" {
            for row in items {
                let mut entry = reference(row);
                entry["group"] = group.clone();
                output.push(entry);
            }
        } else {
            output.push(summarize(&items, Some(group))?);
        }
    }
    Ok(output)
}

fn size(spec: &Value, key: &str, default: usize) -> Result<usize> {
    match spec.get(key) {
        Some(v) => Ok(usize::try_from(
            v.as_u64().with_context(|| format!("invalid {key}"))?,
        )?),
        None => Ok(default),
    }
}

pub fn query(rows: &[Value], spec: &Value) -> Result<Value> {
    evaluate(rows, spec, false)
}

/// A saved answer includes all selected input references and the entire
/// reduction. Never persist a prefix as if it were the complete selection.
pub fn freeze(rows: &[Value], spec: &Value) -> Result<Value> {
    ensure!(
        spec.get("offset").is_none(),
        "remove continuation before saving a selection"
    );
    let mut selection = spec.clone();
    if let Some(obj) = selection.as_object_mut() {
        obj.remove("limit");
    }
    evaluate(rows, &selection, true)
}

fn evaluate(rows: &[Value], spec: &Value, freeze: bool) -> Result<Value> {
    ensure!(spec.is_object() || spec.is_null(), "expected query object");
    for key in spec.as_object().into_iter().flat_map(|obj| obj.keys()) {
        ensure!(
            matches!(
                key.as_str(),
                "op" | "field"
                    | "group_by"
                    | "groups"
                    | "population"
                    | "anchor"
                    | "relation_scope"
                    | "from"
                    | "to"
                    | "node"
                    | "weight_field"
                    | "where"
                    | "unit"
                    | "measure"
                    | "interval"
                    | "track"
                    | "contained"
                    | "anywhere"
                    | "leaf"
                    | "path"
                    | "frame"
                    | "limit"
                    | "offset"
                    | "sort"
                    | "descending"
                    | "percentiles"
                    | "confidence"
                    | "resolution"
                    | "independent"
                    | "adaptive"
                    | "iqr"
                    | "counter"
                    | "modulus"
                    | "max_increment"
                    | "wraps"
                    | "extended"
                    | "continuous"
                    | "ticks_per_second"
                    | "denominator"
                    | "denominator_counter"
                    | "subset"
                    | "max_work"
                    | "max_bytes"
                    | "timeout_ms"
                    | "cancelled"
            ),
            "unsupported query parameter {key}"
        );
    }
    let start = std::time::Instant::now();
    let timeout_ms = size(spec, "timeout_ms", 30_000)?.min(30_000);
    let max_work = size(spec, "max_work", 500_000)?.min(500_000);
    let max_bytes = size(spec, "max_bytes", 16 * 1024 * 1024)?.min(16 * 1024 * 1024);
    ensure!(spec["cancelled"] != true, "query cancelled");
    ensure!(
        rows.len() <= max_work,
        "query work limit exceeded; narrow the input"
    );
    let limit = if freeze {
        max_work.max(1)
    } else {
        size(spec, "limit", 100)?.min(10_000)
    };
    ensure!(limit > 0, "limit must be positive");
    let offset = size(spec, "offset", 0)?;
    let op = spec
        .get("op")
        .map(|v| v.as_str().context("invalid operation"))
        .transpose()?
        .unwrap_or("rows");
    ensure!(
        op == "relations"
            || ["from", "to", "node", "relation_scope"]
                .iter()
                .all(|k| spec.get(*k).is_none()),
        "relation filters require op relations"
    );
    ensure!(
        op == "overlap" || spec.get("anchor").is_none(),
        "anchor requires op overlap"
    );
    let ratio = matches!(op, "ratio" | "share");
    ensure!(
        spec.get("denominator_counter").is_some() == (ratio && spec.get("counter").is_some()),
        "counter ratios require both counter and denominator_counter"
    );
    if ratio {
        ensure!(
            [
                "continuous",
                "extended",
                "modulus",
                "wraps",
                "max_increment"
            ]
            .iter()
            .all(|key| spec.get(*key).is_none()),
            "use separate counter and denominator_counter definitions"
        );
    }
    let stacks = if matches!(op, "paths" | "ranking" | "callers" | "callees")
        || ["leaf", "anywhere", "path"]
            .iter()
            .any(|k| spec.get(k).is_some())
    {
        stacks::Definitions::index(rows)?
    } else {
        stacks::Definitions::default()
    };
    let selected = select::select(rows, spec, &stacks)?;
    let raw = matches!(
        op,
        "rows" | "timeline" | "fields" | "series" | "references" | "overlap"
    );
    let population = spec["population"]
        .as_str()
        .unwrap_or(if raw || op == "count" {
            "rows"
        } else {
            "events"
        });
    ensure!(
        matches!(population, "events" | "rows"),
        "expected rows or events population"
    );
    let (evidence, conflicts) = if population == "events" {
        select::events(&selected.rows, rows, max_bytes)?
    } else {
        (selected.rows.clone(), vec![])
    };
    let version = if matches!(op, "change" | "rate" | "ratio" | "share" | "timeline") {
        2
    } else {
        1
    };
    let mut result = json!({"op":op,"selection":spec,"population":population,"version":version,
        "reported":selected.rows.len(),"included":evidence.len(),"excluded":selected.rejected.len(),
        "indeterminate":selected.unknown,"conflicts":conflicts,
        "limits":{"limit":limit,"offset":offset,"max_work":max_work,"max_bytes":max_bytes,"timeout_ms":timeout_ms}});
    if freeze {
        let mut remaining = max_bytes;
        let mut inputs = Vec::new();
        for row in &selected.rows {
            let reference = reference(row);
            remaining = remaining
                .checked_sub(serde_json::to_vec(&reference)?.len() + 1)
                .context("selection references exceed byte limit, narrow the query")?;
            inputs.push(reference);
        }
        result["inputs"] = Value::Array(inputs);
    }
    let history = || {
        if (matches!(op, "change" | "rate") || ratio && spec.get("counter").is_some())
            && (selected.rows.len() != rows.len() || spec.get("group_by").is_some())
        {
            time::History::new(rows, max_work)
        } else {
            time::History::default()
        }
    };
    let inline = (!freeze).then_some(max_bytes);
    let mut prepaged_total = None;
    let mut output = if !conflicts.is_empty() && !raw {
        result["reason"] = json!("unresolved event identity or conflicting reports");
        vec![]
    } else if spec.get("group_by").is_some() {
        grouped(
            &evidence,
            spec,
            if op == "rows" { "count" } else { op },
            selected.unknown == 0,
            history(),
            inline,
        )?
    } else {
        match op {
            "rows" | "series" => evidence.into_iter().cloned().collect(),
            "references" if spec.get("sort").is_none() => {
                // Membership is already in publication order. Project only this page.
                prepaged_total = Some(evidence.len());
                evidence
                    .iter()
                    .skip(offset)
                    .take(limit)
                    .map(|r| reference(r))
                    .collect()
            }
            "references" => evidence.iter().map(|r| reference(r)).collect(),
            "timeline" => {
                let mut timed = Vec::new();
                for row in &evidence {
                    if let Some(bounds) = time::point_bounds(row)? {
                        let sort_time = time::tick(row)?.unwrap_or(bounds.0);
                        timed.push((timeline::track(row).to_string(), sort_time, *row, bounds));
                    }
                }
                result["untimed"] = json!(evidence.len() - timed.len());
                timed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let interval = time::bounds(spec)?;
                let (skip, take) = if spec.get("sort").is_none() {
                    prepaged_total = Some(timed.len());
                    (offset, limit)
                } else {
                    (0, timed.len())
                };
                timed
                    .into_iter()
                    .skip(skip)
                    .take(take)
                    .map(|(_, _, row, bounds)| timeline::project(row, bounds, interval))
                    .collect::<Result<_>>()?
            }
            "fields" => select::discover(&evidence)?,
            "gpu" => gpu::analyze(&evidence, &mut result)?,
            "operations" => relations::operations(&evidence)?,
            "relations" => relations::relations(&evidence, spec, &mut result)?,
            "overlap" => relations::overlap(&evidence, spec, &mut result)?,

            "paths" | "ranking" | "callers" | "callees" => {
                let filtered = if population == "events" && !selected.rejected.is_empty() {
                    select::filtered_stacks(
                        &evidence,
                        selected
                            .rejected
                            .iter()
                            .copied()
                            .filter(|r| stacks.get(r).is_some()),
                        rows,
                        max_bytes,
                    )
                } else {
                    Ok(selected.rejected)
                };
                // A dispute outside the selection invalidates only the
                // excluded weight, not the independent selected profile.
                let output = stacks::analyze(
                    &evidence,
                    filtered.as_deref().unwrap_or_default(),
                    spec,
                    &mut result,
                    &stacks,
                )?;
                if let Err(reason) = filtered {
                    result["filtered_weight"] = Value::Null;
                    result["filtered_weight_reason"] = json!(reason.to_string());
                }
                output
            }
            _ => grouped(
                &evidence,
                spec,
                op,
                selected.unknown == 0,
                history(),
                inline,
            )?,
        }
    };
    if let Some(key) = spec.get("sort") {
        let key = key.as_str().context("expected sort field")?;
        ensure!(
            output.is_empty() || output.iter().any(|r| field(r, key).is_some()),
            "unsupported sort field {key}"
        );
        output.sort_by(|a, b| {
            let ord = order(
                field(a, key).unwrap_or(&Value::Null),
                field(b, key).unwrap_or(&Value::Null),
            );
            if spec["descending"] == true {
                ord.reverse()
            } else {
                ord
            }
        });
    }
    let total = prepaged_total.unwrap_or(output.len());
    ensure!(offset <= total, "offset outside selection");
    let mut page = Vec::new();
    let mut remaining = if freeze {
        max_bytes
            .checked_sub(serde_json::to_vec(&result)?.len())
            .context("selection metadata exceeds byte limit")?
    } else {
        max_bytes
    };
    let skip = if prepaged_total.is_some() { 0 } else { offset };
    for row in output.into_iter().skip(skip).take(limit) {
        let Some(left) = remaining.checked_sub(serde_json::to_vec(&row)?.len() + 1) else {
            ensure!(
                !page.is_empty(),
                "row exceeds page byte limit at offset {offset}, narrow the query or read a field"
            );
            break;
        };
        remaining = left;
        page.push(row);
    }
    let next = offset + page.len();
    ensure!(
        !freeze || next == total,
        "full selection exceeds limits, narrow the query before saving"
    );
    result["rows"] = Value::Array(page);
    result["total_rows"] = json!(total);
    result["next_offset"] = json!((next < total).then_some(next));
    result["partial_page"] = json!(offset != 0 || next != total);
    ensure!(
        !freeze || serde_json::to_vec(&result)?.len() <= max_bytes,
        "selection exceeds byte limit"
    );
    ensure!(
        start.elapsed().as_millis() < timeout_ms as u128,
        "query time limit exceeded"
    );
    Ok(result)
}
