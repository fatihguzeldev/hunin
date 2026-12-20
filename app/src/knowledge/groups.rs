use super::{
    Calculation,
    arithmetic::{decimal, divide},
    invalid,
};
use crate::measurements::{condition_key, condition_value};
use hunin_core::{
    compare::{self, ComparisonStatus, MeasurementMeaning, Series, Trial},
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
    let input = &cell["inputs"][0];
    Ok(MeasurementMeaning {
        quantity: text("quantity")?,
        unit: text("unit")?,
        // the full selection defines membership, including explicit record restrictions.
        method: json!([
            input["spec"],
            input["field"],
            m["driver"],
            m["schema_digest"]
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
        let required_output_checks =
            super::checks::trial_checks(cell["checks"].as_array().unwrap());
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

fn required_controls(cells: &[Value]) -> BTreeSet<&str> {
    cells
        .iter()
        .filter_map(|cell| cell["conditions"]["controls"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn control_status(cells: &[Value], key: &str) -> &'static str {
    let mut first = None;
    let mut missing = false;
    for cell in cells {
        let conditions = &cell["conditions"];
        missing |= conditions["observed"].get(key).is_none();
        for scope in ["expected", "declared", "observed"] {
            if let Some(value) = conditions[scope].get(key) {
                if first.is_some_and(|v| v != value) {
                    return "different";
                }
                first = Some(value);
            }
        }
    }
    if missing { "unobserved" } else { "matched" }
}

impl Calculation<'_> {
    fn verified_cell(&mut self, input: &Value, view: u64, quantity: Option<&str>) -> Result<Value> {
        let cell = if input["kind"] == "entry" {
            if input["view"].as_u64().is_none_or(|v| v > view) {
                return Err(invalid("input view"));
            }
            let mut entry = self.read(input)?;
            if entry["kind"] != "selection" {
                return Err(invalid("input kind"));
            }
            entry["body"].take()
        } else {
            if input["view"] != view {
                return Err(invalid("mixed revisions"));
            }
            input.clone()
        };
        if quantity.is_some_and(|expected| cell["meaning"]["quantity"] != expected) {
            return Err(invalid("quantity mismatch"));
        }
        run(&cell)?;
        self.verify_scalar(&cell)?;
        Ok(cell)
    }

    fn cells(&mut self, inputs: &[Value], view: u64) -> Result<Vec<Value>> {
        inputs
            .iter()
            .map(|input| self.verified_cell(input, view, None))
            .collect()
    }

    /// a ratio is defined over the same case and observed population.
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
        comparison(&inputs, &cells, baseline.len(), view)
    }

    /// resolve both arms under one budget. stored selections need replay,
    /// while run references already produce a fresh selection at this view.
    pub(crate) fn compare_references(
        &mut self,
        baseline: &[Value],
        changed: &[Value],
        view: u64,
        quantity: &str,
        by: Option<&str>,
        controls: &[String],
    ) -> Result<Value> {
        if by.is_some_and(|k| k != "case" && !condition_key(k))
            || controls.len() > 64
            || controls.iter().enumerate().any(|(i, k)| {
                !condition_key(k) || Some(k.as_str()) == by || controls[..i].contains(k)
            })
        {
            return Err(invalid("comparison conditions"));
        }
        let mut inputs = [baseline, changed].concat();
        let mut cells = Vec::with_capacity(inputs.len());
        for input in &mut inputs {
            let cell = match input["kind"].as_str() {
                Some("entry") => self.verified_cell(input, view, Some(quantity))?,
                Some("run") if input["view"] == view => {
                    let id = input["id"].as_str().ok_or_else(|| invalid("run id"))?;
                    let run = self.store.project().reference(id);
                    let selected = self.select(&run, quantity, None, view)?;
                    *input = selected.clone();
                    selected
                }
                _ => return Err(invalid("comparison reference or view")),
            };
            cells.push(cell);
        }
        distinct(&cells)?;
        if by.is_none() && controls.is_empty() {
            return comparison(&inputs, &cells, baseline.len(), view);
        }
        let mut groups = BTreeMap::<String, Vec<usize>>::new();
        for (i, cell) in cells.iter().enumerate() {
            let c = &cell["conditions"];
            let key = match by {
                None => &Value::Null,
                Some("case") => &cell["inputs"][0]["case"],
                Some(key) => c["expected"]
                    .get(key)
                    .or_else(|| c["observed"].get(key))
                    .unwrap_or(&c["declared"][key]),
            };
            if by.is_some() && !condition_value(key) {
                return Err(invalid("missing comparison binding"));
            }
            groups.entry(key.to_string()).or_default().push(i);
        }
        let mut proofs = Vec::new();
        for (case, indices) in groups {
            let split = indices.partition_point(|i| *i < baseline.len());
            let inputs = indices
                .iter()
                .map(|&i| inputs[i].take())
                .collect::<Vec<_>>();
            let cells = indices.iter().map(|&i| cells[i].take()).collect::<Vec<_>>();
            let mut group = json!({"case":serde_json::from_str::<Value>(&case)?,"controls":{}});
            let mut keys = required_controls(&cells);
            keys.extend(controls.iter().map(String::as_str));
            for key in keys {
                group["controls"][key] = json!(control_status(&cells, key));
            }
            group["trials"] = Value::Array(
                cells
                    .iter()
                    .map(|cell| {
                        json!({
                            "run": cell["inputs"][0]["run"],
                            "conditions": cell["conditions"],
                            "result": cell["result"]
                        })
                    })
                    .collect(),
            );
            if split == 0 || split == cells.len() {
                group["missing"] = json!(if split == 0 { "baseline" } else { "changed" });
                group["inputs"] = Value::Array(inputs);
            } else {
                group["comparison"] = comparison(&inputs, &cells, split, view)?;
            }
            proofs.push(group);
        }
        Ok(json!({"view":view,"group_by":by,"groups":proofs,"descriptive":true}))
    }

    /// group by requested case order. unplanned controls remain separate.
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

fn comparison(inputs: &[Value], cells: &[Value], split: usize, view: u64) -> Result<Value> {
    let (a, b) = cells.split_at(split);
    let (a, b) = (series(a)?, series(b)?);
    let excluded = cells
        .iter()
        .filter(|c| c["result"]["value"].is_null())
        .map(|c| json!({"run":c["inputs"][0]["run"],"reason":c["result"]["reason"]}))
        .collect::<Vec<_>>();
    let mut result = json!({"attempted":cells.len(),"included":a.trials.len()+b.trials.len(),
            "excluded":excluded,"incomplete":!excluded.is_empty(),"status":"incomplete"});
    if !a.trials.is_empty() && !b.trials.is_empty() {
        let mut summary = compare::compare(&a, &b).map_err(|e| invalid(e.0))?;
        for key in required_controls(cells) {
            let status = control_status(cells, key);
            if status != "matched" {
                summary
                    .conditions
                    .push(format!("required control {key} is {status}"));
                if summary.status == ComparisonStatus::Compatible {
                    summary.status = ComparisonStatus::Conditional;
                }
            }
        }
        result["status"] = json!(summary.status);
        result["baseline_mean"] = json!(summary.baseline_mean);
        result["changed_mean"] = json!(summary.changed_mean);
        result["difference"] = json!(summary.difference);
        result["ratio"] = json!(summary.ratio);
        result["qualifications"] = json!(summary.conditions);
        result["checks_preserved"] = json!(summary.declared_output_checks_preserved);
    }
    Ok(
        json!({"method":"compare","version":1,"view":view,"inputs":inputs,
            "conditions":{"baseline":split,"changed":cells.len()-split},
            "meaning":[cells[0]["meaning"],cells[split]["meaning"]],
            "checks":cells.iter().map(|c|&c["checks"]).collect::<Vec<_>>(),"result":result}),
    )
}
