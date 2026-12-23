use anyhow::{Context, Result, ensure};
use hunin_analysis::{deterioration, difference, distribution, field, finite, numeric};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

struct Arm<'a> {
    values: Vec<Value>,
    members: Vec<&'a Value>,
    excluded: Vec<Value>,
    summary: Value,
    checks: bool,
}

fn arm<'a>(rows: &'a [Value], method: &Value) -> Result<Arm<'a>> {
    let key = method["field"].as_str().unwrap_or("value");
    let mut members = vec![];
    let mut values = vec![];
    let mut excluded = vec![];
    let mut checks = !rows.is_empty();
    for row in rows {
        let value = if row.is_number() {
            Some(row)
        } else {
            field(row, key)
        };
        checks &= row["passed"] == true
            || row["checks"]
                .as_array()
                .is_some_and(|v| !v.is_empty() && v.iter().all(|check| check["passed"] == true));
        if let Some(value) = value.filter(|v| v.is_number())
            && row
                .get("status")
                .is_none_or(|v| v == "completed" || v == "complete")
            && row["excluded"] != true
        {
            values.push(value.clone());
            members.push(row);
        } else {
            excluded.push(
                json!({"row":row,"reason":"missing value, excluded or unsuccessful attempt"}),
            );
        }
    }
    let mut summary = distribution(&values, method)?;
    if method["exclude_outliers"] == true {
        let flags = summary["iqr"]["flagged_indices"]
            .as_array()
            .context("exclusion needs IQR rule")?;
        for index in flags.iter().rev() {
            let i = index.as_u64().unwrap() as usize;
            excluded.push(json!({"row":members.remove(i),"reason":"IQR exclusion"}));
            values.remove(i);
        }
        let before = summary;
        summary = distribution(&values, method)?;
        summary["before_exclusion"] = before;
    }
    Ok(Arm {
        values,
        members,
        excluded,
        summary,
        checks,
    })
}

impl Arm<'_> {
    fn report(&self) -> Value {
        json!({"summary":self.summary,"included":self.members,"excluded":self.excluded,"checks_passed":self.checks})
    }
}

fn origins(arm: &Arm) -> BTreeSet<String> {
    arm.members
        .iter()
        .filter_map(|row| {
            row.get("_origin")
                .or_else(|| row.get("_row"))
                .or_else(|| row.get("trial_id"))
        })
        .filter(|v| !v.is_null())
        .map(Value::to_string)
        .collect()
}

pub fn compare(a: &[Value], b: &[Value], method: &Value) -> Result<Value> {
    ensure!(method.is_object(), "comparison method required");
    let a = arm(a, method)?;
    let b = arm(b, method)?;
    ensure!(
        origins(&a).is_disjoint(&origins(&b)),
        "attempted unit reused across independent arms"
    );
    let mut incompatible = vec![];
    let mut mismatched = vec![];
    let mut missing = vec![];
    let all = a
        .members
        .iter()
        .chain(b.members.iter())
        .copied()
        .collect::<Vec<_>>();
    for key in [
        "unit",
        "name",
        "measure",
        "scope",
        "method",
        "boundary",
        "population",
        "denominator",
        "mapping",
        "weighting",
        "quantity",
    ] {
        let expected = method
            .get(key)
            .or_else(|| all.iter().find_map(|v| v.get(key)));
        if let Some(expected) = expected
            && all
                .iter()
                .any(|v| v.get(key).is_some_and(|val| val != expected))
        {
            incompatible.push(key)
        }
    }
    let mut keys = BTreeSet::new();
    if let Some(controls) = method.get("controls") {
        for k in controls.as_array().context("controls must be a list")? {
            keys.insert(k.as_str().context("invalid control name")?);
        }
    }
    for row in &all {
        if let Some(controls) = row["controls"].as_object() {
            keys.extend(controls.keys().map(String::as_str))
        }
        for k in ["driver", "input", "environment", "dependencies"] {
            if row.get(k).is_some() {
                keys.insert(k);
            }
        }
    }
    let mut matched = vec![];
    for key in keys {
        let facts = all
            .iter()
            .map(|v| {
                field(&v["controls"], key)
                    .or_else(|| field(v, key))
                    .unwrap_or(&Value::Null)
            })
            .collect::<Vec<_>>();
        if facts.is_empty() || facts.iter().any(|v| v.is_null()) {
            missing.push(key);
        } else if facts.iter().any(|v| *v != facts[0]) {
            mismatched.push(key);
        } else {
            matched.push(key);
        }
    }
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
    let controlled = missing.is_empty() && mismatched.is_empty() && !matched.is_empty();
    let checked = a.checks && b.checks;
    let planned = method["planned"] == true && method["exclude_outliers"] != true;
    let mut out = json!({"a":a.report(),"b":b.report(),"method":method,"unit":unit,
        "summary":summary,"comparable":comparable,"incompatible":incompatible,"checks_passed":checked,
        "conditions":{"matched":matched,"missing":missing,"changed":mismatched,"controlled":controlled},
        "retrospective":!planned,"difference":null,"ratio":null,"percent_change":null,"decision":"inconclusive"});
    if !comparable {
        return Ok(out);
    }
    let delta = difference(y, x)?;
    out["difference"] = delta.clone();
    if numeric(x)? != 0. {
        out["ratio"] = finite(numeric(y)? / numeric(x)?)?;
        out["percent_change"] = finite(numeric(&delta)? / numeric(x)? * 100.)?;
    }
    let mut shared = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for r in &all {
        if let Some(id) = r.get("_recording").or_else(|| r.get("recording"))
            && !id.is_null()
            && !seen.insert(id.to_string())
        {
            shared.insert(id.to_string());
        }
    }
    out["shared_recordings"] = json!(shared);
    let eligible = shared.is_empty()
        && a.excluded.is_empty()
        && b.excluded.is_empty()
        && all
            .iter()
            .all(|v| v.get("coverage").is_none_or(|s| s == "complete"));
    let qualified = eligible
        && planned
        && controlled
        && checked
        && a.values.len() > 1
        && b.values.len() > 1
        && unit.is_some();
    out["descriptive_only"] = json!(!qualified);
    if let Some(key) = method.get("pair_by") {
        let key = key.as_str().context("pair_by requires a field name")?;
        let mut groups: BTreeMap<String, [Vec<usize>; 2]> = BTreeMap::new();
        let mut unmatched = vec![];
        for (side, arm) in [&a, &b].iter().enumerate() {
            for (i, row) in arm.members.iter().enumerate() {
                if let Some(id) = field(row, key).filter(|v| !v.is_null()) {
                    groups.entry(id.to_string()).or_default()[side].push(i);
                } else {
                    unmatched.push(json!({"side":side,"member":i,"reason":"missing pair key"}));
                }
            }
        }
        let mut pairs = vec![];
        let mut differences = vec![];
        for (key, ids) in groups {
            if let ([i], [j]) = (ids[0].as_slice(), ids[1].as_slice()) {
                let diff = difference(&b.values[*j], &a.values[*i])?;
                pairs.push(json!({"key":serde_json::from_str::<Value>(&key)?,"a":i,"b":j,"difference":diff}));
                differences.push(diff);
            } else {
                unmatched.push(json!({"key":key,"indices":ids,"reason":"unmatched or ambiguous"}));
            }
        }
        let mut pairing = method.clone();
        if !eligible || !unmatched.is_empty() {
            pairing["independent"] = json!(false);
            out["descriptive_only"] = json!(true);
        }
        let summary = distribution(&differences, &pairing)?;
        if let Some(tol) = method.get("tolerance") {
            ensure!(
                method.get("tolerance_unit").is_none_or(|u| Some(u) == unit),
                "tolerance and interval units differ"
            );
            ensure!(
                method.get("scale").is_none_or(|s| s == "absolute"),
                "absolute paired interval required"
            );
            if qualified && unmatched.is_empty() {
                let verdict = deterioration(
                    &summary["interval"]["bounds"],
                    method["direction"].as_str().context("direction required")?,
                    tol,
                )?;
                out["decision"] = verdict["decision"].clone();
                out["deterioration"] = verdict;
            }
        }
        out["paired"] = json!({"pairs":pairs,"unmatched":unmatched,"differences":summary});
    }
    Ok(out)
}
