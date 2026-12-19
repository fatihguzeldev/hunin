use super::{Result, complete, only, text};
use crate::knowledge::Calculation;
use hunin_core::project::Project;
use serde_json::{Value, json};

fn reference(project: &Project, r: &Value, revision: u64) -> Result<u64> {
    only(r, "kind id project view")?;
    if r.get("project")
        .is_some_and(|b| *b != json!(project.binding()))
    {
        return Err("foreign project".into());
    }
    text(r, "id")?;
    if !matches!(text(r, "kind")?, "run" | "entry") {
        return Err("expected run or selection".into());
    }
    r["view"]
        .as_u64()
        .filter(|v| *v <= revision)
        .ok_or("invalid reference view".into())
}
fn retained(view: u64, data: Value) -> Value {
    let mut reply = complete(data);
    reply["view"] = json!(view);
    reply
}

fn inputs(arm: &Value) -> Result<&[Value]> {
    let items = match arm {
        Value::Object(_) => std::slice::from_ref(arm),
        Value::Array(items) => items.as_slice(),
        _ => return Err("expected run references or a selection".into()),
    };
    if items.is_empty() || items.len() > 256 {
        return Err("expected 1..256 trials per arm".into());
    }
    Ok(items)
}

pub(super) fn compare(project: &Project, a: &Value) -> Result<Value> {
    let quantity = text(a, "quantity")?;
    let arm = inputs(&a["baseline"])?;
    let other = inputs(&a["changed"])?;
    let group = a.get("group_by").map(|_| text(a, "group_by")).transpose()?;
    let controls: Vec<String> =
        serde_json::from_value(a.get("controls").cloned().unwrap_or(json!([])))?;
    let grouped = group.is_some() || !controls.is_empty();
    let revision = project.revision()?;
    for r in arm.iter().chain(other) {
        reference(project, r, revision)?;
    }
    let view = arm
        .iter()
        .chain(other)
        .find(|r| r["kind"] == "run")
        .map(|r| r["view"].as_u64().ok_or("pin the run view"))
        .transpose()?
        .unwrap_or(revision);
    if matches!(quantity, "process_cpu" | "capture_elapsed")
        && arm.iter().chain(other).all(|r| r["kind"] == "run")
    {
        if grouped {
            return Err("select a retained quantity to group by case or check controls".into());
        }
        let metric = if quantity == "process_cpu" {
            crate::CaptureMetric::ProcessCpu
        } else {
            crate::CaptureMetric::CaptureElapsed
        };
        let runs = |items: &[Value]| {
            items
                .iter()
                .map(|r| -> Result<_> {
                    if r["kind"] != "run" || r["view"] != revision {
                        return Err("resource comparison requires current run references".into());
                    }
                    Ok(project.reference(text(r, "id")?))
                })
                .collect::<Result<Vec<_>>>()
        };
        let c = crate::compare_runs(project, &runs(arm)?, &runs(other)?, metric)?;
        if c.revision != revision {
            return Err("evidence view changed".into());
        }
        return Ok(retained(
            view,
            json!({
                "quantity": quantity,
                "view": view,
                "baseline": arm,
                "changed": other,
                "result": {
                    "inputs": match c.inputs { crate::DeclaredInputs::Match=>"match",crate::DeclaredInputs::Differ=>"differ",crate::DeclaredInputs::Unknown=>"unknown" },
                    "method":c.baseline.meaning.method,"population":c.baseline.meaning.population,
                    "metric":c.baseline.meaning.quantity,"unit":"ns",
                    "difference": c.summary.difference,
                    "ratio": c.summary.ratio,
                    "status": c.summary.status,
                    "baseline_mean": c.summary.baseline_mean,
                    "changed_mean": c.summary.changed_mean,
                    "qualifications": c.summary.conditions,
                    "checks_preserved": c.summary.declared_output_checks_preserved
                }
            }),
        ));
    }
    let result = Calculation::profile(project)
        .compare_references(arm, other, view, quantity, group, &controls)?;
    Ok(retained(view, result))
}

pub(super) fn calculate(project: &Project, a: &Value) -> Result<Value> {
    let d = &a["details"];
    only(a, "action ref lookup details project")?;
    let revision = project.revision()?;
    let (run, view) = match (a.get("ref"), a.get("lookup")) {
        (Some(r), None) if r["kind"] == "run" => (
            Some(project.reference(text(r, "id")?)),
            reference(project, r, revision)?,
        ),
        (None, Some(l)) => {
            only(l, "run")?;
            (Some(project.reference(text(l, "run")?)), revision)
        }
        (None, None) => (None, revision),
        _ => return Err("expected one pinned run or lookup".into()),
    };
    if run.is_some() && a["action"] != "select" {
        return Err("use the inputs in details for a ratio or series".into());
    }
    let mut calc = Calculation::profile(project);
    Ok(retained(
        view,
        match text(a, "action")? {
            "select" => {
                let run = run.as_ref().ok_or("specify a run")?;
                if d.get("quantity").is_none() && d.get("spec").is_none() {
                    calc.outputs(run, view)?
                } else {
                    calc.select(run, text(d, "quantity")?, d.get("spec"), view)?
                }
            }
            "ratio" => calc.ratio(&d["numerator"], &d["denominator"], text(d, "unit")?, view)?,
            "series" => calc.series(
                text(d, "by")?,
                d["order"].as_array().ok_or("order")?,
                d["inputs"].as_array().ok_or("inputs")?,
                view,
            )?,
            _ => return Err("unknown calculation".into()),
        },
    ))
}
