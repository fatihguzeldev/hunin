//! Resolve members from a single authorized project view. Arithmetic and
//! statistical eligibility stay in the experiments engine.
use crate::{access::Scope, text, workspace};
use anyhow::{Context, Result, ensure};
use hunin_analysis::field;
use hunin_experiments::workload;
use hunin_project::{Change, View, id};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Evidence {
    items: BTreeMap<String, Value>,
    links: BTreeSet<String>,
    members: BTreeSet<String>,
    observations: BTreeSet<String>,
    inputs: Vec<Value>,
    bytes: usize,
}

impl Evidence {
    fn account(&mut self, value: &Value) -> Result<()> {
        self.bytes += serde_json::to_vec(value)?.len();
        ensure!(
            self.bytes <= 32 * 1024 * 1024,
            "comparison input exceeds 32 MiB"
        );
        Ok(())
    }

    fn load(&mut self, v: &View, scope: Option<&Scope>, id: &str) -> Result<()> {
        if self.items.contains_key(id) {
            return Ok(());
        }
        let item = match scope {
            Some(policy) => policy.item(v, id)?,
            None => workspace::get(v, id)?,
        };
        ensure!(
            item.get("unavailable").is_none(),
            "comparison evidence unavailable"
        );
        self.account(&item)?;
        self.links.insert(id.to_owned());
        for link in item["links"].as_array().context("missing evidence links")? {
            self.links
                .insert(link.as_str().context("invalid link")?.to_owned());
        }
        self.items.insert(id.to_owned(), item);
        Ok(())
    }

    fn arm(
        &mut self,
        v: &View,
        scope: Option<&Scope>,
        args: &Value,
        side: &str,
        key: &str,
    ) -> Result<Vec<Value>> {
        let mut arm = vec![];
        for input in args[side]
            .as_array()
            .context("expected comparison references")?
        {
            let selection = input.get("selection").is_some();
            let (kind, allowed): (&str, &[&str]) = if selection {
                ("selection", &["selection", "row"])
            } else {
                ("experiment", &["experiment", "case", "position"])
            };
            let id = text(input, kind)?;
            ensure!(
                input
                    .as_object()
                    .unwrap()
                    .keys()
                    .all(|k| allowed.contains(&k.as_str())),
                "unexpected member property"
            );
            self.load(v, scope, id)?;
            let item = &self.items[id];
            ensure!(item["kind"] == kind, "unexpected comparison member kind");
            let start = arm.len();
            let mut trace =
                json!({"side":side,"reference":input,"version":item["version"],"start":start});
            if selection {
                trace["view"] = item["view"].clone();
                trace["query"] = item["query"].clone();
                trace["source"] = item["source"].clone();
                trace["artifact"] = item["artifact"].clone();
                trace["dependencies"] = item["dependencies"].clone();
                arm.push(from_selection(item, input, key)?);
            } else {
                ensure!(
                    !workspace::active(&item["status"]) && item["status"] != "uncertain",
                    "experiment has unsettled work"
                );
                let case = text(input, "case")?;
                let trials = item["preview"]["trials"]
                    .as_array()
                    .context("missing trial schedule")?;
                for (i, trial) in trials.iter().enumerate() {
                    if trial["case"] == case && input.get("position").is_none_or(|p| p == i) {
                        arm.push(from_trial(item, trial, i, key)?);
                    }
                }
                ensure!(arm.len() > start, "unknown scheduled case or position");
                trace["status"] = item["status"].clone();
                trace["reason"] = item["summary"]["reason"].clone();
            }
            trace["count"] = json!(arm.len() - start);
            for member in &arm[start..] {
                self.account(member)?;
                ensure!(
                    self.members.insert(member["_member"].to_string()),
                    "attempted unit reused"
                );
                let mut observations = BTreeSet::new();
                let references = [
                    &member["refs"],
                    &member["continuity_refs"],
                    &member["numerator_change"]["continuity_refs"],
                    &member["denominator_change"]["continuity_refs"],
                ]
                .into_iter()
                .filter(|_| member.get("_row").is_none())
                .filter_map(Value::as_array)
                .flatten();
                for row in std::iter::once(member).chain(references) {
                    if let Some(id) = row.get("_origin").or_else(|| row.get("_row")) {
                        observations.insert(id.to_string());
                    }
                }
                ensure!(
                    observations.is_disjoint(&self.observations),
                    "observation reused across comparison members"
                );
                self.observations.extend(observations);
            }
            self.account(&trace)?;
            self.inputs.push(trace);
        }
        Ok(arm)
    }
}

fn from_selection(item: &Value, input: &Value, key: &str) -> Result<Value> {
    let answer = &item["result"];
    let result = &answer["result"];
    let rows = answer["rows"].as_array().context("missing frozen rows")?;
    let index = match input.get("row") {
        Some(v) => usize::try_from(v.as_u64().context("expected row number")?)?,
        None => {
            ensure!(rows.len() <= 1, "select a row from the saved answer");
            0
        }
    };
    let mut member = if rows.is_empty() && input.get("row").is_none() {
        json!({"reason":result.get("reason").cloned().unwrap_or(json!("no selected row"))})
    } else {
        rows.get(index).context("saved row unavailable")?.clone()
    };
    ensure!(member.is_object(), "invalid saved answer");
    // 'paired' describes an interval, not an execution verdict. Only a
    // calculated operation with an exact duration can enter this comparison.
    if result["op"] == "operations"
        && key == "duration"
        && member["status"] == "paired"
        && member["duration"].is_number()
    {
        member["operation_status"] = member.as_object_mut().unwrap().remove("status").unwrap();
    }
    member["_member"] = json!([item["id"], index]);
    if member.get("_recording").is_none() {
        member["_recording"] = item["input"].clone();
    }
    if let Some(unit) =
        field(&member["units"], key).or_else(|| member["fields"].get(key)?.get("unit"))
    {
        member["unit"] = unit.clone();
    } else if result["op"] == "count" {
        member["unit"] = json!("count");
    } else if member.get("unit").is_none() && !result["unit"].is_null() {
        member["unit"] = result["unit"].clone();
    }
    let mut projection = json!({"op":result["op"],"version":result["version"],"population":result["population"],"field":key});
    for option in [
        "field",
        "measure",
        "denominator",
        "counter",
        "denominator_counter",
        "ticks_per_second",
        "extended",
        "modulus",
        "continuous",
        "weight_field",
        "group_by",
        "percentiles",
    ] {
        if let Some(definition) = result["selection"].get(option) {
            let mut definition = definition.clone();
            // Wrap counts and proven bounds apply to the individual interval.
            // Compare the counter definitions and keep each reading in the trace.
            if matches!(option, "counter" | "denominator_counter")
                && let Some(object) = definition.as_object_mut()
            {
                object.remove("wraps");
                object.remove("max_increment");
            }
            projection["query"][option] = definition;
        }
    }
    member["_projection"] = projection;
    if !answer["subjects"].as_array().is_some_and(|subjects| {
        subjects.iter().all(|s| {
            s["status"] == "complete"
                && s["summary"]["coverage"] != "unknown"
                && s["summary"]["coverage"] != "partial"
        })
    }) || answer["provisional"] == true
        || result["partial_page"] == true
        || result["conflicts"] != json!([])
        || result["indeterminate"] != 0
        || member["missing"].as_u64().unwrap_or(0) > 0
    {
        member["complete"] = json!(false);
    }
    if !item["dependencies"]
        .as_object()
        .is_none_or(|d| d.is_empty())
    {
        ensure!(
            member.get("controls").is_none_or(Value::is_object),
            "expected controls map"
        );
        member["controls"]["selection_dependencies"] = item["dependencies"].clone();
    }
    Ok(member)
}

fn from_trial(item: &Value, trial: &Value, position: usize, key: &str) -> Result<Value> {
    let attempt = &item["history"][position];
    let actual = &attempt["actual"];
    let plan = &trial["plan"];
    let preview = &trial["preview"];
    let mut row = json!({"_member":[item["id"],position],"trial_id":[item["id"],position],
        "_projection":{"op":"trial","field":key,"version":item["preview"]["version"]},
        "case":trial["case"],"position":position,"pair":trial["pair"],"block":trial["block"],
        "controls":{"mode":preview.get("mode").unwrap_or(&plan["mode"]),"warmups":trial["warmups"],
         "sources":plan.get("sources").cloned().unwrap_or_else(||json!(["process"]))}});
    if let Some(prep) = trial.get("preparation").or_else(|| {
        let source = usize::try_from(trial["prepared_by"].as_u64()?).ok()?;
        item["preview"]["trials"].get(source)?.get("preparation")
    }) {
        row["controls"]["preparation"] = prep.clone();
    }
    // Retain collector-specific controls, preferring the resolved identity over
    // a path. The dispatch digest mixes private and deliberately varied inputs.
    for (name, setting) in plan.as_object().context("missing trial plan")? {
        match name.as_str() {
            "env" | "stdin" => row["controls"][name] = json!("unknown"),
            "checks" | "redact_args" | "pid" | "mode" | "sdk_check_scope" => {}
            _ => row["controls"][name] = setting.clone(),
        }
    }
    if let Some(scopes) = preview
        .get("sdk_check_scope")
        .or_else(|| plan.get("sdk_check_scope"))
        && scopes.as_object().is_some_and(|s| !s.is_empty())
    {
        row["controls"]["sdk_check_scope"] = scopes.clone();
    }
    if let Some(bindings) = preview["binding"].as_object() {
        for (name, binding) in bindings {
            if name != "plan_sha256" {
                row["controls"][name] = binding.clone();
            }
        }
    }
    for name in ["interval_ms", "duration_ms", "preparation_ms"] {
        if let Some(limit) = preview.get(name) {
            row["controls"][name] = limit.clone();
        }
    }
    ensure!(
        row.get(key).is_none() && !key.starts_with('_'),
        "select a measured trial field"
    );
    if attempt.is_null() {
        row["status"] = json!("unstarted");
        row["reason"] = item["summary"]["reason"].clone();
        return Ok(row);
    }
    ensure!(
        attempt["case"] == trial["case"] && attempt["position"] == position,
        "trial schedule changed"
    );
    let recording = text(actual, "recording")?;
    ensure!(
        item["links"]
            .as_array()
            .is_some_and(|links| links.iter().any(|r| r == recording)),
        "missing trial recording"
    );
    let mut checks = actual["checks"].as_array().cloned().unwrap_or_default();
    for check in attempt["checks"].as_array().into_iter().flatten() {
        let mut verdict = check.clone();
        verdict["name"] = check["check"]["field"].clone();
        checks.push(verdict);
    }
    row["controls"]["reference"] = Value::Array(
        checks
            .iter()
            .map(|check| {
                json!([
                    check["name"],
                    check.get("expected").unwrap_or(&check["check"]["equals"])
                ])
            })
            .collect(),
    );
    row["_recording"] = json!(recording);
    row["status"] = actual["status"].clone();
    row["preparation"] = actual["preparation"].clone();
    row["coverage"] = actual["measurement"].clone();
    row["blockers"] = attempt["blockers"].clone();
    if !actual["runtime"].is_null() {
        row["controls"]["runtime"] = actual["runtime"].clone();
    }
    row["passed"] =
        json!(!checks.is_empty() && attempt["passed"] == true && actual["preparation"] == "passed");
    row["checks"] = json!(checks);
    if actual.get("phase").is_some_and(|role| role != "measure") {
        row["excluded"] = json!(true);
        row["reason"] = json!("measurement never started");
        return Ok(row);
    }
    if key == "workload.elapsed_ns" || key == "workload.units_per_second" {
        let report = &actual["workload"];
        row["workload"] = report.clone();
        row["boundary"] = json!("application-reported workload interval");
        if key == "workload.elapsed_ns" {
            row["unit"] = json!("ns");
            row["completed_work"] = report["completed_work"].clone();
        } else {
            row["unit"] = json!("units/s");
            row["denominator"] = json!("application elapsed_ns");
            row["controls"]["budget_ns"] = report["budget_ns"].clone();
        }
        if report.is_null() || report.get("reason").is_some() || row["passed"] != true {
            row["excluded"] = json!(true);
            row["reason"] = report
                .get("reason")
                .cloned()
                .unwrap_or(json!("workload or output check unavailable or failed"));
        }
        return Ok(row);
    }
    if let Some(external) = actual.get("external") {
        row["shared_target"] = actual["target"].clone();
        row["controls"]["external_boundary"] = external["definition"].clone();
        if key == "external.interval_ns" {
            row["unit"] = json!("ns");
            row["boundary"] = json!("participant acknowledgements on observer clock");
            row["completed_work"] = external["report"]["completed_work"].clone();
        }
    }
    if key == "duration_ns" {
        row["unit"] = json!("ns");
        row["boundary"] = actual
            .get("duration_scope")
            .cloned()
            .unwrap_or(json!("capture duration"));
    }
    if let Some(value) = field(actual, key) {
        ensure!(
            row.get(key).is_none(),
            "field conflicts with trial metadata"
        );
        row[key] = value.clone();
    }
    Ok(row)
}

fn declaration<'a>(
    evidence: &'a Evidence,
    a: &[Value],
    b: &[Value],
    method: &Value,
) -> Option<&'a Value> {
    if evidence.items.len() != 1 {
        return None;
    }
    let item = evidence.items.values().next()?;
    if item["kind"] != "experiment" {
        return None;
    }
    let bound = item["preview"].get("comparison")?;
    if bound["version"] != 1 || &bound["method"] != method {
        return None;
    }
    for (side, arm) in [("a", a), ("b", b)] {
        let positions = bound["positions"][side].as_array()?;
        if arm.len() != positions.len()
            || !arm
                .iter()
                .zip(positions)
                .all(|(r, i)| r["case"] == bound[side] && r["position"] == *i)
        {
            return None;
        }
    }
    Some(bound)
}

pub fn read(v: &View, args: &Value, scope: Option<&Scope>) -> Result<Value> {
    let mut method = args["method"].clone();
    ensure!(method.is_object(), "comparison method required");
    let key = method
        .get("field")
        .map(|f| f.as_str().context("expected field name"))
        .transpose()?
        .unwrap_or("value");
    let count = |side: &str| args[side].as_array().map_or(0, Vec::len);
    ensure!(
        count("a") + count("b") <= 1024,
        "too many comparison references"
    );
    let mut evidence = Evidence::default();
    let a = evidence.arm(v, scope, args, "a", key)?;
    let b = evidence.arm(v, scope, args, "b", key)?;
    let declared = declaration(&evidence, &a, &b, &method);
    method["planned"] = json!(declared.is_some());
    if let Some(bound) = declared {
        method["adaptive"] = bound["adaptive"].clone();
        method["planned_counts"] = json!({"a":a.len(),"b":b.len()});
    } else {
        method["independent"] = json!(false);
    }
    let mut report = if workload::requested(&method) {
        for item in evidence.items.values() {
            let original = &item["preview"]["comparison"]["method"];
            ensure!(
                item["kind"] == "experiment"
                    && ["field", "completed_work", "budget_ns", "required_checks"]
                        .iter()
                        .all(|k| original[*k] == method[*k]),
                "application measurements require the original trial field, bounds and output checks"
            );
        }
        hunin_experiments::compare_trials(&a, &b, &method)?
    } else {
        hunin_experiments::compare(&a, &b, &method)?
    };
    report["requested_method"] = args["method"].clone();
    if let Some(bound) = declared {
        report["basis"] = json!("predeclared method and ordered positions");
        report["declaration"] = bound.clone();
    } else {
        report["basis"] = json!("retrospective membership or method");
    }
    report["view"] = json!(v.revision);
    report["links"] = json!(evidence.links);
    report["inputs"] = Value::Array(evidence.inputs);
    ensure!(
        serde_json::to_vec(&report)?.len() <= 16 * 1024 * 1024,
        "comparison exceeds 16 MiB"
    );
    Ok(report)
}

pub fn save(c: &Change, args: &Value) -> Result<Value> {
    let view = c.at(text(args, "revision")?)?;
    let result = read(&view, args, None)?;
    let item = c.put(
        json!({"id":id(),"kind":"comparison","title":args["title"],"links":result["links"],
        "view":view.revision,"dependencies":args.get("dependencies").cloned().unwrap_or(json!({})),
        "method_version":1,"result":result}),
    )?;
    Ok(json!({"id":item["id"],"status":"saved"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_resolved_sdk_check_populations_including_defaults() {
        let member = |case: &str, explicit: Option<&str>| {
            let item = json!({"id":case,"links":[case],"history":[{"case":case,"position":0,
                "actual":{"recording":case,"status":"complete","duration_ns":1,"preparation":"passed"}}]});
            let mut trial = json!({"case":case,"warmups":0,"plan":{"mode":"prepared"},
                "preview":{"sdk_check_scope":{"answer":explicit.unwrap_or("latest"),"ok":"all"}}});
            trial["plan"]["sdk_check_scope"]["ok"] = json!("all");
            if let Some(scope) = explicit {
                trial["plan"]["sdk_check_scope"]["answer"] = json!(scope);
            }
            from_trial(&item, &trial, 0, "duration_ns").unwrap()
        };
        for (scope, same) in [("latest", true), ("one", false), ("all", false)] {
            let result = hunin_experiments::compare(
                &[member("a", None)],
                &[member("b", Some(scope))],
                &json!({"field":"duration_ns"}),
            )
            .unwrap();
            let conditions = &result["conditions"];
            assert_eq!(conditions["controlled"], same);
            assert_eq!(
                conditions["changed"],
                if same {
                    json!([])
                } else {
                    json!(["sdk_check_scope"])
                }
            );
        }
    }

    #[test]
    fn changed_observers_and_bound_inputs_block_a_controlled_comparison() {
        let member = |case: &str, device: u32| {
            let item = json!({"id":case,"links":[case],"history":[{"case":case,"position":0,
                "actual":{"recording":case,"status":"complete","duration_ns":1,"preparation":"passed"}}]});
            let trial = json!({"case":case,"warmups":0,
                "plan":{"mode":"prepared","gpu":{"device":device},"browser_script":"same.js"},
                "preview":{"binding":{"browser_script":{"path":"same.js","sha256":case},
                    "conversion":{"tool":{"sha256":case}},"plan_sha256":case}}});
            from_trial(&item, &trial, 0, "duration_ns").unwrap()
        };
        let result = hunin_experiments::compare(
            &[member("a", 0)],
            &[member("b", 1)],
            &json!({"field":"duration_ns","vary":["gpu"]}),
        )
        .unwrap();
        assert_eq!(
            result["conditions"]["changed"],
            json!(["browser_script", "conversion"])
        );
        assert_eq!(result["conditions"]["planned_variation"], json!(["gpu"]));
        assert_eq!(result["conditions"]["controlled"], false);
    }
}
