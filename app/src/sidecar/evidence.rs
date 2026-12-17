use super::{Result, complete, only, text};
use crate::{
    knowledge::{
        self, Calculation,
        artifact::{Import, Retention},
    },
    measurements::{FromRun, Origin, Registry},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hunin_core::{
    knowledge::Store,
    project::{Project, ProjectBinding},
};
use serde_json::{Value, json};

pub(super) fn registry<'a>(s: &'a Store, b: &'a ProjectBinding, write: bool) -> Registry<'a> {
    Registry {
        store: s,
        project: b,
        register: write,
        artifacts: write,
    }
}
pub fn derive(key: &str, d: &Value) -> Result<FromRun> {
    Ok(FromRun {
        key: key.into(),
        run: d["run"].clone(),
        request: d.get("request").cloned(),
        sources: serde_json::from_value(d.get("sources").cloned().unwrap_or(json!({})))?,
        records: serde_json::from_value(d.get("records").cloned().unwrap_or(json!({})))?,
        additions: d.get("additions").cloned().unwrap_or(json!({})),
    })
}

fn register(r: &Registry<'_>, id: &str, b: &Value) -> Result<Value> {
    let prev = b
        .get("previous")
        .ok_or("expected previous, null on creation")?
        .clone();
    Ok(match text(b, "origin")? {
        "direct" => {
            only(b, "origin previous method")?;
            r.register(id, prev, Origin::Direct(b["method"].clone()))?
        }
        "manifest" if b.get("artifact").is_some() => {
            only(b, "origin previous artifact")?;
            r.register(id, prev, Origin::Artifact(b["artifact"].clone()))?
        }
        "manifest" => {
            only(b, "origin previous length sha256 bytes")?;
            let bytes = STANDARD.decode(text(b, "bytes")?)?;
            r.register(
                id,
                prev,
                Origin::Manifest {
                    length: b["length"].as_u64().ok_or("length")?,
                    sha256: text(b, "sha256")?,
                    bytes: Some(&bytes),
                },
            )?
        }
        "from_run" => {
            only(
                b,
                "origin previous key run request sources records additions",
            )?;
            r.register(id, prev, Origin::Run(&derive(text(b, "key")?, b)?))?
        }
        _ => return Err("unknown registration origin".into()),
    })
}
pub fn save(s: &Store, a: &Value) -> Result<Value> {
    let binding = s.project().binding();
    let r = registry(s, &binding, true);
    let id = text(a, "request_id")?;
    let b = &a["body"];
    let receipt = match text(a, "kind")? {
        "method" => register(&r, id, b)?,
        "retire_method" => {
            only(b, "key previous")?;
            r.retire(id, text(b, "key")?, b["previous"].clone())?
        }
        "artifact" => {
            only(b, "format bytes range locator")?;
            let bytes = STANDARD.decode(text(b, "bytes")?)?;
            let mode = match (b.get("range"), b.get("locator")) {
                (Some(range), None) => Retention::Excerpt {
                    range: serde_json::from_value(range.clone())?,
                },
                (None, Some(_)) => Retention::External {
                    locator: text(b, "locator")?.into(),
                },
                (None, None) => Retention::Retained,
                _ => return Err("choose excerpt or external".into()),
            };
            let mut input = Import::new(&bytes, text(b, "format")?, mode);
            input.investigation = a["investigation"].as_str().map(String::from);
            input.selectors =
                serde_json::from_value(a.get("selectors").cloned().unwrap_or(json!([])))?;
            input.retain(s, &binding, id, || Ok(&bytes))?
        }
        "materialize" => {
            only(b, "artifact bytes")?;
            let bytes = STANDARD.decode(text(b, "bytes")?)?;
            knowledge::artifact::materialize(s, &binding, id, &b["artifact"], |_| Ok(&bytes))?
        }
        "batch" => knowledge::save(s, &binding, id, b.clone())?,
        "inquiry" => knowledge::save(s, &binding, id, json!({"new_investigation":b,"entries":[]}))?,
        kind => {
            let mut item = json!({"version":1,"kind":kind});
            for k in [
                "investigation",
                "selectors",
                "links",
                "attributes",
                "body",
                "replaces",
                "revision_reason",
                "withdrawn",
            ] {
                if let Some(x) = a.get(k) {
                    item[k] = x.clone()
                }
            }
            if a.get("text").is_some() {
                if !matches!(kind, "question" | "note") || !b.is_null() {
                    return Err("choose body or shorthand text".into());
                }
                item["body"] = json!({"text":text(a,"text")?});
                if kind == "question" {
                    item["body"]["state"] = json!("open")
                }
            }
            if let Some(on) = a.get("on") {
                if a.get("links").is_some() {
                    return Err("choose on or links".into());
                }
                item["links"] = json!([{"role":"on","ref":on}])
            }
            let mut batch = json!({});
            if let Some(new) = a.get("new_investigation") {
                if a.get("investigation").is_some() {
                    return Err("choose an existing or new investigation".into());
                }
                batch["new_investigation"] = new.clone();
                item["investigation"] = json!({"new":true});
            }
            batch["entries"] = json!([item]);
            knowledge::save(s, &binding, id, batch)?
        }
    };
    Ok(json!({"status":"committed","receipt":receipt}))
}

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

fn inputs(arm: &Value) -> Result<Vec<Value>> {
    let items = if arm.is_object() {
        vec![arm.clone()]
    } else {
        arm.as_array()
            .ok_or("expected run references or a selection")?
            .clone()
    };
    if items.is_empty() || items.len() > 256 {
        return Err("expected 1..256 trials per arm".into());
    }
    Ok(items)
}
fn cells(project: &Project, arm: &Value, quantity: &str, view: u64) -> Result<Vec<Value>> {
    let mut calc = Calculation::new(project);
    let store = Store::new(project.clone());
    inputs(arm)?
        .into_iter()
        .map(|r| {
            if r["view"].as_u64().is_none_or(|x| x > view) {
                return Err("invalid reference view".into());
            }
            if r["kind"] == "entry" {
                let saved = store.resolve(&r)?;
                if saved["kind"] != "selection" || saved["body"]["meaning"]["quantity"] != quantity
                {
                    return Err("selection quantity mismatch".into());
                }
                return Ok(r);
            }
            if r["kind"] != "run" || r["view"] != view {
                return Err("expected run references pinned at the same view".into());
            }
            Ok(calc.select(&project.reference(text(&r, "id")?), quantity, None, view)?)
        })
        .collect()
}
pub fn compare(project: &Project, a: &Value) -> Result<Value> {
    let quantity = text(a, "quantity")?;
    let arm = inputs(&a["baseline"])?;
    let other = inputs(&a["changed"])?;
    let group = a.get("group_by").map(|_| text(a, "group_by")).transpose()?;
    let controls: Vec<String> =
        serde_json::from_value(a.get("controls").cloned().unwrap_or(json!([])))?;
    let grouped = group.is_some() || !controls.is_empty();
    let revision = project.revision()?;
    for r in arm.iter().chain(&other) {
        reference(project, r, revision)?;
    }
    let view = arm
        .iter()
        .chain(&other)
        .find(|r| r["kind"] == "run")
        .map(|r| r["view"].as_u64().ok_or("pin the run view"))
        .transpose()?
        .unwrap_or(revision);
    if matches!(quantity, "process_cpu" | "capture_elapsed")
        && arm.iter().chain(&other).all(|r| r["kind"] == "run")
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
        let c = crate::compare_runs(project, &runs(&arm)?, &runs(&other)?, metric)?;
        if c.revision != revision {
            return Err("evidence view changed".into());
        }
        return Ok(retained(
            view,
            json!({"quantity":quantity,"view":view,"baseline":arm,"changed":other,
            "result":{"difference":c.summary.difference,"ratio":c.summary.ratio,"status":format!("{:?}",c.summary.status).to_lowercase(),"baseline_mean":c.summary.baseline_mean,"changed_mean":c.summary.changed_mean,"qualifications":c.summary.conditions,"checks_preserved":c.summary.declared_output_checks_preserved}}),
        ));
    }
    let lhs = cells(project, &a["baseline"], quantity, view)?;
    let rhs = cells(project, &a["changed"], quantity, view)?;
    let mut calc = Calculation::new(project);
    Ok(retained(
        view,
        if grouped {
            calc.compare_cases(&lhs, &rhs, view, group, &controls)?
        } else {
            calc.compare(&lhs, &rhs, view)?
        },
    ))
}
pub fn calculate(project: &Project, a: &Value) -> Result<Value> {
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
    let mut calc = Calculation::new(project);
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
