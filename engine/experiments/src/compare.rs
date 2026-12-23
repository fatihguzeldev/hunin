use anyhow::{Context, Result, ensure};
use hunin_analysis::{
    completed_work, deterioration, difference, distribution, field, finite, numeric,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

struct Arm<'a> {
    values: Vec<Value>,
    members: Vec<&'a Value>,
    excluded: Vec<Value>,
    summary: Value,
    checks: bool,
    counts: Value,
    complete: bool,
}

fn passed(check: &Value) -> bool {
    (check["passed"] == true || check["verdict"] == "passed")
        && check.get("verdict").is_none_or(|v| v == "passed")
        && check.get("passed").is_none_or(|v| v == true)
        && check["withdrawn"] != true
        && check["invalidated"] != true
}

fn checks_passed(row: &Value, required: &[Value]) -> bool {
    let checks = row["checks"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let named = required
        .iter()
        .all(|name| checks.iter().filter(|v| &v["name"] == name).count() == 1);
    named
        && checks.iter().all(passed)
        && row["withdrawn"] != true
        && row["invalidated"] != true
        && (passed(row)
            || (!checks.is_empty() && row.get("passed").is_none() && row.get("verdict").is_none()))
}

fn arm<'a>(rows: &'a [Value], method: &Value, label: &str, required: &[Value]) -> Result<Arm<'a>> {
    let key = method["field"].as_str().unwrap_or("value");
    let mut members = vec![];
    let mut values = vec![];
    let mut excluded = vec![];
    let mut checks = !rows.is_empty();
    let mut attempted = 0;
    let mut observed = 0;
    let mut complete = true;
    let planned = match method["planned_counts"].get(label) {
        Some(n) => usize::try_from(n.as_u64().context("invalid planned count")?)?,
        None => rows.len(),
    };
    ensure!(
        planned >= rows.len(),
        "planned count below supplied members in arm {label}"
    );
    for (index, row) in rows.iter().enumerate() {
        let value = if row.is_number() {
            Some(row)
        } else {
            field(row, key)
        }
        .filter(|v| v.is_number());
        let started = row["status"] != "unstarted";
        attempted += usize::from(started);
        observed += usize::from(started && value.is_some());
        checks &= checks_passed(row, required);
        complete &= row.get("coverage").is_none_or(|v| v == "complete")
            && row["complete"] != false
            && row["lost"] != true
            && row["dropped"].as_u64().unwrap_or(0) == 0;
        let reason = if !started {
            Some("unstarted")
        } else if row["excluded"] == true {
            Some("excluded")
        } else if row["warmup"] == true {
            Some("preparation")
        } else if row["replay"] == true {
            Some("profiler replay")
        } else if row
            .get("status")
            .is_some_and(|v| v != "completed" && v != "complete")
        {
            Some("unsuccessful attempt")
        } else if value.is_none() {
            Some("missing value")
        } else {
            None
        };
        if let Some(reason) = reason {
            excluded.push(json!({"index":index,"row":row,"reason":reason}));
        } else if let Some(v) = value {
            members.push(row);
            values.push(v.clone());
        }
    }
    complete &= excluded.is_empty() && planned == attempted;
    let mut statistics = method.clone();
    if !complete {
        statistics["independent"] = json!(false)
    }
    let mut summary = distribution(&values, &statistics)?;
    if method["exclude_outliers"] == true && !values.is_empty() {
        let flags = summary["iqr"]["flagged_indices"]
            .as_array()
            .context("exclusion needs IQR rule")?;
        for index in flags.iter().rev() {
            let i = index.as_u64().unwrap() as usize;
            excluded.push(json!({"row":members.remove(i),"reason":"IQR exclusion"}));
            values.remove(i);
        }
        let before = summary;
        summary = distribution(&values, &statistics)?;
        summary["before_exclusion"] = before;
        complete = false;
    }
    let counts = json!({"planned":planned,"attempted":attempted,"observed":observed,"unstarted":planned-attempted,
        "included":values.len(),"excluded":excluded.len(),"unsupplied":planned-rows.len()});
    Ok(Arm {
        values,
        members,
        excluded,
        summary,
        checks,
        counts,
        complete,
    })
}

impl Arm<'_> {
    fn report(&self) -> Value {
        json!({"summary":self.summary,"included":self.members,"excluded":self.excluded,"counts":self.counts,
            "checks_passed":self.checks,"complete":self.complete})
    }
}

pub(crate) fn key_list<'a>(method: &'a Value, key: &str) -> Result<&'a [Value]> {
    let Some(v) = method.get(key) else {
        return Ok(&[]);
    };
    let list = v
        .as_array()
        .with_context(|| format!("{key} must be a list"))?;
    ensure!(
        list.iter()
            .all(|v| v.as_str().is_some_and(|s| !s.is_empty())),
        "invalid name in {key}"
    );
    Ok(list)
}

fn unknown(fact: &Value) -> bool {
    match fact {
        Value::Object(o) => o.is_empty() || o.values().any(unknown),
        Value::Array(a) => a.iter().any(unknown),
        _ => {
            fact.is_null()
                || matches!(
                    fact.as_str(),
                    Some("" | "unknown" | "unavailable" | "[redacted]")
                )
        }
    }
}

fn conditions(rows: &[&Value], method: &Value) -> Result<Value> {
    let required = key_list(method, "controls")?;
    let vary = key_list(method, "vary")?;
    ensure!(
        required.iter().all(|k| !vary.contains(k)),
        "cannot vary a required control"
    );
    let mut keys = BTreeSet::new();
    for k in required.iter().chain(vary) {
        keys.insert(k.as_str().unwrap());
    }
    for row in rows {
        if let Some(controls) = row.get("controls") {
            keys.extend(
                controls
                    .as_object()
                    .context("invalid observed controls")?
                    .keys()
                    .map(String::as_str),
            )
        }
        for k in [
            "driver",
            "input",
            "environment",
            "dependencies",
            "device",
            "observer",
            "preparation",
            "build",
            "completed_work",
            "reference",
            "check_version",
        ] {
            if row.get(k).is_some() {
                keys.insert(k);
            }
        }
    }
    ensure!(
        keys.len().saturating_mul(rows.len()) <= 2_000_000,
        "control comparison limit exceeded"
    );
    let mut matched = vec![];
    let mut changed = vec![];
    let mut missing = vec![];
    let mut varied = vec![];
    for key in keys {
        let facts = rows
            .iter()
            .map(|v| {
                if key == "completed_work" {
                    completed_work(v)
                } else {
                    field(&v["controls"], key).or_else(|| field(v, key))
                }
                .unwrap_or(&Value::Null)
            })
            .collect::<Vec<_>>();
        if facts.is_empty() || facts.iter().any(|v| unknown(v)) {
            missing.push(key);
        } else if facts.iter().any(|v| *v != facts[0]) {
            if vary.iter().any(|v| v == key) {
                varied.push(key)
            } else {
                changed.push(key);
            }
        } else {
            matched.push(key);
        }
    }
    let controlled = missing.is_empty()
        && changed.is_empty()
        && matched.iter().any(|k| !vary.iter().any(|v| v == *k));
    Ok(
        json!({"matched":matched,"missing":missing,"changed":changed,"planned_variation":varied,"controlled":controlled}),
    )
}

fn compatibility(rows: &[&Value], method: &Value) -> Vec<&'static str> {
    let mut incompatible = vec![];
    let elapsed = matches!(method["field"].as_str(), Some("duration_ns" | "elapsed_ns"))
        || matches!(
            method
                .get("unit")
                .or_else(|| rows.iter().find_map(|r| r.get("unit")))
                .and_then(Value::as_str),
            Some("ns" | "us" | "µs" | "ms" | "s")
        );
    if elapsed
        && let Some(work) = method
            .get("completed_work")
            .or_else(|| rows.iter().find_map(|r| completed_work(r)))
        && (unknown(work) || rows.iter().any(|r| completed_work(r) != Some(work)))
    {
        incompatible.push("completed_work");
    }
    for key in [
        "unit",
        "name",
        "measure",
        "scope",
        "method",
        "boundary",
        "population",
        "denominator",
        "denominator_unit",
        "numerator_unit",
        "mapping",
        "weighting",
        "quantity",
        "_projection",
        "clock_unit",
        "role",
        "scale",
    ] {
        // A saved ratio stores its observed divisor here. Its definition
        // (including which field supplied the divisor) is in the projection.
        if key == "denominator"
            && rows.iter().all(|r| {
                matches!(r["_projection"]["op"].as_str(), Some("ratio" | "share"))
                    && r["_projection"]["query"]["denominator"].is_string()
                    && r["denominator"].is_number()
            })
        {
            continue;
        }
        let expected = method
            .get(key)
            .or_else(|| rows.iter().find_map(|v| v.get(key)));
        if let Some(expected) = expected
            && (unknown(expected)
                || rows
                    .iter()
                    .any(|v| v.get(key).or_else(|| method.get(key)) != Some(expected)))
        {
            incompatible.push(key)
        }
    }
    incompatible
}

fn shared_units(rows: &[&Value]) -> Result<Vec<Value>> {
    let mut seen = BTreeSet::new();
    let mut recordings = BTreeSet::new();
    let mut shared = BTreeMap::new();
    for r in rows {
        for name in ["_origin", "_row", "trial_id"] {
            if let Some(id) = r.get(name).filter(|id| !id.is_null()) {
                ensure!(
                    seen.insert((name, id.to_string())),
                    "attempted unit reused: {name} {id}"
                );
            }
        }
        if let Some(id) = r
            .get("_recording")
            .or_else(|| r.get("recording"))
            .filter(|v| !v.is_null())
            && !recordings.insert(id.to_string())
        {
            shared.insert(id.to_string(), id.clone());
        }
    }
    Ok(shared.into_values().collect())
}

fn paired(a: &Arm, b: &Arm, method: &Value, key: &str, eligible: bool) -> Result<Value> {
    let block_key = method
        .get("block_by")
        .map(|v| v.as_str().context("invalid block_by"))
        .transpose()?;
    let mut groups: BTreeMap<String, [Vec<usize>; 2]> = BTreeMap::new();
    let mut unmatched = vec![];
    for (side, arm) in [a, b].iter().enumerate() {
        for (i, row) in arm.members.iter().enumerate() {
            let pair = field(row, key).filter(|v| !v.is_null());
            let block = block_key
                .and_then(|k| field(row, k))
                .filter(|v| !v.is_null());
            if let Some(id) = pair
                && (block_key.is_none() || block.is_some())
            {
                groups.entry(json!([block, id]).to_string()).or_default()[side].push(i);
            } else {
                unmatched
                    .push(json!({"side":side,"member":i,"reason":"missing pair or block key"}));
            }
        }
    }
    let mut pairs = vec![];
    let mut differences = vec![];
    let mut blocks = BTreeMap::<String, Vec<Value>>::new();
    let rates = method["field"] == "workload.units_per_second";
    let (mut above, mut within) = (0usize, 0usize);
    for (key, ids) in groups {
        let group: Value = serde_json::from_str(&key)?;
        if let ([i], [j]) = (ids[0].as_slice(), ids[1].as_slice()) {
            let diff = if rates {
                let (value, exceeded) =
                    super::workload::pair(a.members[*i], b.members[*j], method)?;
                match exceeded {
                    Some(true) => above += 1,
                    Some(false) => within += 1,
                    None => {}
                }
                value
            } else {
                difference(&b.values[*j], &a.values[*i])?
            };
            pairs.push(json!({"key":group[1],"block":group[0],"a":i,"b":j,"difference":diff}));
            if block_key.is_some() {
                blocks
                    .entry(group[0].to_string())
                    .or_default()
                    .push(diff.clone());
            }
            differences.push(diff);
        } else {
            unmatched.push(json!({"key":group[1],"block":group[0],"indices":ids,"reason":"unmatched or ambiguous"}));
        }
    }
    let dependent = blocks.values().any(|v| v.len() > 1);
    let mut by_block = vec![];
    for (key, values) in blocks {
        by_block.push(json!({"block":serde_json::from_str::<Value>(&key)?,"differences":distribution(&values,&json!({}))?}));
    }
    let mut pairing = method.clone();
    if !eligible || !unmatched.is_empty() || dependent {
        pairing["independent"] = json!(false)
    }
    let mut summary = distribution(&differences, &pairing)?;
    if let Some(interval) = summary.get_mut("interval") {
        interval["unit_of_independence"] = json!("whole pair");
    }
    if rates {
        summary["arithmetic"] = json!(
            "exact count and time cross-products, binary64 display without a rounding error bound"
        );
        if let Some(tolerance) = method.get("tolerance") {
            summary["threshold"] = json!({"tolerance":tolerance,"direction":method["direction"],
                "above":above,"within":within,"unresolved":differences.len()-above-within});
        }
    }
    Ok(
        json!({"pairs":pairs,"unmatched":unmatched,"differences":summary,"blocks":by_block,"shared_block":dependent}),
    )
}

pub fn compare(a: &[Value], b: &[Value], method: &Value) -> Result<Value> {
    ensure!(
        !super::workload::requested(method),
        "application measurements require recorded experiment positions"
    );
    compare_trials(a, b, method)
}

pub fn compare_trials(a: &[Value], b: &[Value], method: &Value) -> Result<Value> {
    ensure!(method.is_object(), "comparison method required");
    ensure!(
        a.len().saturating_add(b.len()) <= 500_000,
        "too many members"
    );
    let mut targets = BTreeSet::new();
    let mut shared_targets = BTreeSet::new();
    for target in a
        .iter()
        .chain(b)
        .filter_map(|r| r["shared_target"].as_str())
    {
        if !targets.insert(target) {
            shared_targets.insert(target);
        }
    }
    let mut adjusted;
    let method = if shared_targets.is_empty() {
        method
    } else {
        adjusted = method.clone();
        adjusted["independent"] = json!(false);
        &adjusted
    };
    let required = key_list(method, "required_checks")?;
    let a = arm(a, method, "a", required)?;
    let b = arm(b, method, "b", required)?;
    let all = a
        .members
        .iter()
        .chain(&b.members)
        .copied()
        .collect::<Vec<_>>();
    let shared = shared_units(&all)?;
    let incompatible = compatibility(&all, method);
    let controls = conditions(&all, method)?;
    let summary = method["summary"].as_str().unwrap_or("median");
    ensure!(
        matches!(summary, "mean" | "median" | "min" | "max" | "sum"),
        "unsupported summary statistic"
    );
    let x = &a.summary[summary];
    let y = &b.summary[summary];
    let unit = method
        .get("unit")
        .or_else(|| all.iter().find_map(|r| r.get("unit")));
    let comparable = incompatible.is_empty() && x.is_number() && y.is_number();
    let checked = a.checks && b.checks;
    let planned = method["planned"] == true && method["exclude_outliers"] != true;
    let eligible = shared_targets.is_empty() && shared.is_empty() && a.complete && b.complete;
    let qualified = comparable
        && eligible
        && planned
        && controls["controlled"] == true
        && checked
        && a.values.len() > 1
        && b.values.len() > 1
        && unit.is_some();
    let mut out = json!({"a":a.report(),"b":b.report(),"method":method,"unit":unit,"version":1,
        "summary":summary,"comparable":comparable,"incompatible":incompatible,"checks_passed":checked,
        "conditions":controls,"shared_recordings":shared,"shared_targets":shared_targets,"descriptive_only":!qualified,
        "retrospective":!planned,"difference":null,"ratio":null,"percent_change":null,"decision":"inconclusive"});
    if !comparable {
        return Ok(out);
    }
    let delta = difference(y, x)?;
    out["difference"] = delta.clone();
    if numeric(x)? != 0. && method["scale"] != "interval" {
        out["ratio"] = finite(numeric(y)? / numeric(x)?)?;
        out["percent_change"] = finite(numeric(&delta)? / numeric(x)? * 100.)?;
    }
    if let Some(key) = method.get("pair_by") {
        let key = key.as_str().context("pair_by requires a field name")?;
        let pairing = paired(&a, &b, method, key, eligible)?;
        let complete = pairing["unmatched"] == json!([]) && pairing["shared_block"] == false;
        if !complete {
            out["descriptive_only"] = json!(true);
        }
        if let Some(tol) = method.get("tolerance") {
            ensure!(
                method.get("tolerance_unit").is_none_or(|u| Some(u) == unit),
                "tolerance and interval units differ"
            );
            ensure!(
                method.get("scale").is_none_or(|s| s == "absolute"),
                "absolute paired interval required"
            );
            ensure!(
                summary == "median",
                "median interval cannot test a different summary"
            );
            if qualified && complete {
                let mut verdict = deterioration(
                    &pairing["differences"]["interval"]["bounds"],
                    method["direction"].as_str().context("direction required")?,
                    tol,
                )?;
                if let Some(test) = pairing["differences"].get("threshold")
                    && let Some(k) = pairing["differences"]["interval"]["rank"].as_u64()
                {
                    // The kth order statistic exceeds tolerance precisely
                    // when at least n+1-k pairs do. Test the exact fractions
                    // on each side before any presentation rounding.
                    let needed = pairing["differences"]["count"].as_u64().unwrap() + 1 - k;
                    verdict["decision"] = json!(if test["above"].as_u64().unwrap() >= needed {
                        "regression"
                    } else if test["within"].as_u64().unwrap() >= needed {
                        "within tolerance"
                    } else {
                        "inconclusive"
                    });
                    verdict["basis"] =
                        json!("paired counts and elapsed times against decimal tolerance");
                    verdict["required_pairs"] = json!(needed);
                }
                out["decision"] = verdict["decision"].clone();
                out["deterioration"] = verdict;
                out["decision_quantity"] = json!("median paired difference");
            }
        }
        out["paired"] = pairing;
    }
    Ok(out)
}
