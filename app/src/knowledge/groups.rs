use super::{
    Calculation,
    arithmetic::{decimal, divide},
    invalid,
};
use crate::measurements::{condition_key, condition_value};
use hunin_core::{
    compare::{self, CheckOutcome, ComparisonStatus, MeasurementMeaning, Series, Trial},
    project::Result,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn run(cell: &Value) -> Result<&str> {
    cell["inputs"][0]["run"]["id"]
        .as_str()
        .ok_or_else(|| invalid("trial"))
}

fn meaning(cell: &Value) -> Result<MeasurementMeaning> {
    let m = &cell["meaning"];
    let text = |k: &str| {
        m[k].as_str()
            .map(str::to_owned)
            .ok_or_else(|| invalid("meaning"))
    };
    let spec = &cell["inputs"][0]["spec"];
    Ok(MeasurementMeaning {
        quantity: text("quantity")?,
        unit: text("unit")?,
        method: json!([
            m["method"],
            m["version"],
            m["driver"],
            spec["where"],
            spec["field"],
            cell["inputs"][0]["field"]
        ])
        .to_string(),
        population: json!([m["population"], m["boundary"]]).to_string(),
        denominator: text("denominator")?,
        aggregation: text("aggregation")?,
    })
}

fn series(trials: &[Value]) -> Result<Series> {
    let mut series = Series {
        meaning: meaning(trials.first().ok_or_else(|| invalid("empty arm"))?)?,
        trials: vec![],
    };
    for cell in trials {
        if series.meaning != meaning(cell)? {
            return Err(invalid("mixed arm meanings"));
        }
        if cell["result"]["value"].is_null() {
            continue;
        }
        let mut required_output_checks = BTreeMap::new();
        for check in cell["checks"].as_array().unwrap() {
            let scope = json!([check["scope"], check["expectation"]["id"]]).to_string();
            let verdict = match check["outcome"].as_str() {
                Some("failed") => CheckOutcome::Failed,
                Some("passed")
                    if check["mechanism"] == "computed" && check["conflict"] == false =>
                {
                    CheckOutcome::Passed
                }
                _ => CheckOutcome::Missing,
            };
            required_output_checks.insert(scope, verdict);
        }
        let controls = &cell["conditions"];
        let conditions = BTreeMap::from([
            ("declared".into(), controls["declared"].to_string()),
            ("expected".into(), controls["expected"].to_string()),
            ("observed".into(), controls["observed"].to_string()),
        ]);
        series.trials.push(Trial {
            run: run(cell)?.into(),
            value: decimal(&cell["result"]["value"])?,
            conditions,
            complete_coverage: cell["result"]["coverage"] == "complete"
                && controls["application_success"] != false
                && controls["parser_success"] != false,
            required_output_checks,
        });
    }
    series.trials.sort_by(|a, b| a.run.cmp(&b.run));
    Ok(series)
}

fn distinct(cells: &[Value]) -> Result<()> {
    let mut runs = BTreeSet::new();
    for cell in cells {
        if !runs.insert(run(cell)?) {
            return Err(invalid("duplicate trial"));
        }
    }
    Ok(())
}

impl Calculation<'_> {
    fn cells(&mut self, inputs: &[Value], view: u64) -> Result<Vec<Value>> {
        inputs
            .iter()
            .map(|input| {
                let entry;
                let cell = if input["kind"] == "entry" {
                    if input["view"].as_u64().is_none_or(|v| v > view) {
                        return Err(invalid("input view"));
                    }
                    entry = self.read(input)?;
                    if entry["kind"] != "selection" {
                        return Err(invalid("input kind"));
                    }
                    &entry["body"]
                } else {
                    if input["view"] != view {
                        return Err(invalid("mixed revisions"));
                    }
                    input
                };
                run(cell)?;
                self.verify_scalar(cell)?;
                Ok(cell.clone())
            })
            .collect()
    }

    /// A ratio is defined over the same case and observed population.
    pub fn ratio(
        &mut self,
        numerator: &Value,
        denominator: &Value,
        unit: &str,
        view: u64,
    ) -> Result<Value> {
        let inputs = [numerator.clone(), denominator.clone()];
        let cells = self.cells(&inputs, view)?;
        let [a, b] = cells.as_slice() else {
            unreachable!()
        };
        if unit.trim().is_empty()
            || unit.len() > 256
            || unit.contains(char::is_control)
            || run(a)? != run(b)?
            || a["meaning"]["population"] != b["meaning"]["population"]
            || a["meaning"]["boundary"] != b["meaning"]["boundary"]
        {
            return Err(invalid("ratio population, boundary or unit"));
        }
        let (n, d) = (&a["result"]["value"], &b["result"]["value"]);
        let (value, reason) = if n.is_null() || d.is_null() {
            (Value::Null, json!("missing operand"))
        } else if decimal(d)? == 0.0 {
            (Value::Null, json!("undefined ratio"))
        } else {
            (divide(decimal(n)?, decimal(d)?)?, Value::Null)
        };
        let complete = cells.iter().all(|c| c["result"]["coverage"] == "complete");
        Ok(
            json!({"method":"ratio","version":1,"view":view,"inputs":inputs,
            "meaning":{"numerator":a["meaning"],"denominator":b["meaning"],"unit":unit},
            "conditions":a["conditions"],"checks":[a["checks"],b["checks"]],
            "result":{"numerator":n,"denominator":d,"value":value,"unit":unit,"reason":reason,"complete":complete}}),
        )
    }

    pub fn compare(&mut self, baseline: &[Value], changed: &[Value], view: u64) -> Result<Value> {
        let inputs = [baseline, changed].concat();
        let cells = self.cells(&inputs, view)?;
        distinct(&cells)?;
        let (a, b) = cells.split_at(baseline.len());
        let (a, b) = (series(a)?, series(b)?);
        let excluded = cells
            .iter()
            .filter(|c| c["result"]["value"].is_null())
            .map(|c| json!({"run":c["inputs"][0]["run"],"reason":c["result"]["reason"]}))
            .collect::<Vec<_>>();
        let mut result = json!({"attempted":cells.len(),"included":a.trials.len()+b.trials.len(),
            "excluded":excluded,"incomplete":!excluded.is_empty(),"status":"incomplete"});
        if !a.trials.is_empty() && !b.trials.is_empty() {
            let summary = compare::compare(&a, &b).map_err(|e| invalid(e.0))?;
            let status = match summary.status {
                ComparisonStatus::Compatible => "compatible",
                ComparisonStatus::Conditional => "conditional",
                ComparisonStatus::Incompatible => "incompatible",
                ComparisonStatus::UndefinedRatio => "undefined_ratio",
            };
            result["status"] = json!(status);
            result["baseline_mean"] = json!(summary.baseline_mean);
            result["changed_mean"] = json!(summary.changed_mean);
            result["difference"] = json!(summary.difference);
            result["ratio"] = json!(summary.ratio);
            result["qualifications"] = json!(summary.conditions);
            result["checks_preserved"] = json!(summary.declared_output_checks_preserved);
        }
        Ok(
            json!({"method":"compare","version":1,"view":view,"inputs":inputs,
            "conditions":{"baseline":baseline.len(),"changed":changed.len()},
            "meaning":[cells[0]["meaning"],cells[baseline.len()]["meaning"]],
            "checks":cells.iter().map(|c|&c["checks"]).collect::<Vec<_>>(),"result":result}),
        )
    }

    /// Group by requested case order. Unplanned controls remain separate.
    pub fn series(
        &mut self,
        by: &str,
        order: &[Value],
        inputs: &[Value],
        view: u64,
    ) -> Result<Value> {
        if !condition_key(by)
            || order.is_empty()
            || order.len() > 256
            || order
                .iter()
                .enumerate()
                .any(|(i, v)| !condition_value(v) || order[..i].contains(v))
        {
            return Err(invalid("series cases"));
        }
        let cells = self.cells(inputs, view)?;
        distinct(&cells)?;
        let first = cells.first().ok_or_else(|| invalid("empty series"))?;
        let mut groups = Vec::<Value>::new();
        for (i, cell) in cells.iter().enumerate() {
            if meaning(first)? != meaning(cell)? {
                return Err(invalid("series meaning"));
            }
            let conditions = &cell["conditions"];
            let mut fixed = json!({});
            for section in ["declared", "expected", "observed"] {
                if let Some(m) = conditions[section].as_object() {
                    for (k, v) in m {
                        if k != by {
                            fixed[k] = v.clone()
                        }
                    }
                }
            }
            let expected = conditions["expected"].get(by);
            let observed = conditions["observed"].get(by);
            let bound = expected
                .or(observed)
                .or_else(|| conditions["declared"].get(by))
                .ok_or_else(|| invalid("missing series binding"))?;
            let index = order
                .iter()
                .position(|v| v == bound)
                .ok_or_else(|| invalid("unexpected series case"))?;
            let group = if let Some(n) = groups.iter().position(|g| g["controls"] == fixed) {
                n
            } else {
                groups.push(json!({"controls":fixed,"points":order.iter().map(|v|json!({"case":v,"replicates":[]})).collect::<Vec<_>>() }));
                groups.len() - 1
            };
            let planned = conditions["variables"]
                .as_array()
                .is_some_and(|keys| keys.contains(&json!(by)))
                && expected.is_some();
            groups[group]["points"][index]["replicates"]
                .as_array_mut()
                .unwrap()
                .push(json!({
                "index":i,"result":cell["result"],"planned":planned,"observed":observed,
                "matched":planned && expected==observed}));
        }
        Ok(
            json!({"method":"series","version":1,"view":view,"inputs":inputs,"meaning":first["meaning"],
            "conditions":{"by":by,"order":order},"checks":cells.iter().map(|c|&c["checks"]).collect::<Vec<_>>(),
            "result":{"groups":groups}}),
        )
    }
}
