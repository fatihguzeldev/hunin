//! execution authority is local to this host. method entries never contain
//! executable paths. a binding selects one case or one reviewed observation.
use super::{
    Result, State,
    host::{Config, Producer},
    only,
    state::fingerprint,
    text, workspace,
};
use crate::{
    measurements::{Binding, Grant, Plan},
    needs,
    probe::ProbePlan,
};
use hunin_core::{knowledge::Store, project::Project};
use serde_json::{Value, json};
use std::path::PathBuf;

fn probe(config: &Config, state: &State, workload: PathBuf, runtime: &str) -> Result<ProbePlan> {
    let executable = if runtime == "executable" && config.permits("execute_binary", "") {
        workload.clone()
    } else {
        config.runtimes.get(runtime).ok_or("denied")?.clone()
    };
    let w = workspace::verified_snapshot(state, &workload)?;
    let browser = w["browser"]
        .as_str()
        .map(|kind| config.browsers.get(kind).cloned().ok_or("denied"))
        .transpose()?;
    Ok(ProbePlan {
        runtime: serde_json::from_value(json!(runtime))?,
        executable,
        workload,
        profile: browser.is_some(),
        browser,
        xdebug_extension: None,
    })
}

fn files(p: &ProbePlan) -> Result<Value> {
    let mut paths = vec![&p.executable, &p.workload];
    paths.extend(p.xdebug_extension.iter());
    if let Some(b) = &p.browser {
        paths.push(&b.executable);
        paths.extend(b.driver.iter());
        paths.extend(b.babel_node.iter());
        paths.extend(b.safari_scripts.iter());
    }
    let mut hashes = vec![];
    for path in paths {
        if !path.is_absolute() || !path.is_file() {
            return Err("stale_binding".into());
        }
        hashes.push(crate::inputs::file_digest(path)?);
    }
    Ok(json!({"plan":fingerprint(&json!(p)),"files":hashes}))
}

pub fn intent(p: &Value, plan: &ProbePlan) -> Result<Value> {
    let mut i = p["details"].clone();
    if !i.is_object() {
        return Err("missing measurement details".into());
    }
    for key in [
        "runtime",
        "need",
        "requirements",
        "quantity",
        "population",
        "boundary",
        "observations",
        "target",
    ] {
        if let Some(v) = p.get(key) {
            i[key] = v.clone()
        }
    }
    if i.get("runtime").is_some_and(|r| *r != json!(plan.runtime)) {
        return Err("runtime mismatch".into());
    }
    i["kind"] = json!("one_off");
    i["runtime"] = json!(plan.runtime);
    i["collector"] = json!(
        plan.select(
            i.get("collector")
                .cloned()
                .map(serde_json::from_value)
                .transpose()?,
            i["function"].as_str()
        )?
    );
    text(&i, "input")?;
    if i.get("observations").is_none() {
        text(&i, "boundary")?;
    }
    validate_probe(plan, &i)?;
    Ok(i)
}

pub fn validate_probe(plan: &ProbePlan, i: &Value) -> Result<()> {
    if i["input"]
        .as_str()
        .is_none_or(|s| s.trim().is_empty() || s.len() > 256)
    {
        return Err("input identity".into());
    }
    let collector = plan.select(
        i.get("collector")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?,
        i["function"].as_str(),
    )?;
    if let Some(schemas) = i.get("schemas") {
        plan.validate_schemas(collector, schemas)?;
    }
    if i.get("quantities").is_some() || i.get("checks").is_some() {
        crate::measurements::validate_probe_outputs(plan, collector, i)?;
    }
    needs::check(i, None)?;
    Ok(())
}

fn method(store: &Store, b: &Value, driver: Producer) -> Result<Binding> {
    let entry = store.resolve(&b["definition"])?;
    let definition = &entry["body"]["definition"];
    let mut roots = vec![];
    let mut effects = "run one approved case with the bound host driver";
    let plan = match driver {
        Producer::Probe(p) => {
            for path in [&p.executable, &p.workload]
                .into_iter()
                .chain(p.xdebug_extension.iter())
            {
                roots.push(
                    path.canonicalize()?
                        .parent()
                        .ok_or("file parent")?
                        .to_owned(),
                )
            }
            if let Some(browser) = &p.browser {
                for path in std::iter::once(&browser.executable)
                    .chain(browser.driver.iter())
                    .chain(browser.babel_node.iter())
                    .chain(browser.safari_scripts.iter())
                {
                    roots.push(
                        path.canonicalize()?
                            .parent()
                            .ok_or("browser parent")?
                            .to_owned(),
                    )
                }
                roots.extend(browser.babel_root.iter().cloned());
            }
            Plan::Probe(*p)
        }
        Producer::Import { parser } => {
            let driver = &definition["driver"];
            if parser != super::import::parser()
                || ["name", "version", "sha256"]
                    .iter()
                    .any(|key| driver[*key] != parser[*key])
            {
                return Err("unapproved parser identity".into());
            }
            effects = "decode a retained hunin.records/1 artifact in-process";
            Plan::Import(super::import::decoder(&definition["schemas"])?)
        }
        Producer::Capture {
            capture,
            executable,
            workload,
            xdebug_extension,
        } => {
            for path in [&executable, &workload]
                .into_iter()
                .chain(xdebug_extension.iter())
            {
                roots.push(
                    path.canonicalize()?
                        .parent()
                        .ok_or("file parent")?
                        .to_owned(),
                );
            }
            Plan::Capture {
                runtime: capture,
                executable,
                workload,
                xdebug_extension,
            }
        }
        Producer::Native(n) => {
            roots.push(n.directory.clone());
            roots.push(
                n.executable
                    .canonicalize()?
                    .parent()
                    .ok_or("file parent")?
                    .to_owned(),
            );
            Plan::Native(n)
        }
    };
    let role = definition["quantities"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .chain(definition["checks"].as_array().into_iter().flatten())
        .find_map(|q| q["source"].as_str())
        .unwrap_or(match plan {
            Plan::Probe(_) => "probe",
            Plan::Native(_) => "native",
            Plan::Import(_) => "import",
            Plan::Capture { .. } => "capture",
        });
    Ok(Binding::approve(
        store,
        "local",
        &b["definition"],
        text(b, "case")?,
        Grant {
            plan,
            source_role: role.into(),
            protected_roots: roots,
            inputs: Default::default(),
            conditions: Default::default(),
            effects: effects.into(),
        },
    )?)
}

fn resolve(config: &Config, state: &State, b: &Value) -> Result<Producer> {
    if let Some(source) = b["source"].as_str() {
        return config.producers.get(source).cloned().ok_or("denied".into());
    }
    let path = PathBuf::from(text(b, "workload")?);
    Ok(Producer::Probe(Box::new(probe(
        config,
        state,
        path,
        text(b, "runtime")?,
    )?)))
}

pub fn restore(store: &Store, config: &Config, state: &State, b: &Value) -> Result<Binding> {
    let m = method(store, b, resolve(config, state, b)?)?;
    Ok(m.restore_revision(text(b, "binding_revision")?, text(b, "digest")?)?)
}

pub fn approved(config: &Config, state: &State, b: &Value) -> Result<ProbePlan> {
    let Producer::Probe(p) = resolve(config, state, b)? else {
        return Err("expected approved probe".into());
    };
    if files(&p)? != b["digest"] {
        return Err("stale_binding".into());
    }
    Ok(*p)
}

pub fn configure(config: &Config, store: &Store, state: &State, a: &Value) -> Result<Value> {
    let d = &a["details"];
    if a["action"] == "unbind" {
        only(d, "binding_revision")?;
        let rev = text(d, "binding_revision")?;
        let b = state.get("binding", rev)?.ok_or("stale_binding")?;
        let _lease = state.binding_lease(rev, true)?;
        state.remove("binding", rev)?;
        if let Some(path) = b["workload"].as_str() {
            workspace::cleanup(state, path.as_ref())?
        }
        return Ok(json!({"status":"committed","receipt":{"binding_revision":rev}}));
    }
    only(d, "producer definition case proposal digest")?;
    let source = &d["producer"];
    let mut b = json!({"source":source});
    if source.is_object() {
        let expected = text(d, "digest")?;
        let (runtime, path) = workspace::snapshot(store.project(), state, source, expected)?;
        b["runtime"] = json!(runtime);
        b["workload"] = json!(path);
    }
    let result = (|| -> Result<Value> {
        let driver = resolve(config, state, &b)?;
        let rev = if let Some(def) = d.get("definition") {
            if d.get("proposal").is_some() {
                return Err("choose method or proposal".into());
            }
            b["definition"] = def.clone();
            b["case"] = d["case"].clone();
            let m = method(store, &b, driver)?;
            b["digest"] = json!(m.plan_sha256());
            m.revision().to_owned()
        } else {
            let Producer::Probe(p) = driver else {
                return Err("this producer requires a method".into());
            };
            let proposal = needs::proposal(&json!({"proposal":d["proposal"]}))?;
            let mut i = intent(&proposal, &p)?;
            if i["producer"] != *source || d.get("case").is_some() {
                return Err("conflicting producer".into());
            }
            b["digest"] = files(&p)?;
            let rev = Project::new_id()?;
            i["producer"] = json!(rev);
            i["binding_revision"] = json!(rev);
            b["intent"] = i;
            rev
        };
        b["binding_revision"] = json!(rev);
        if !state.try_put("binding", &rev, &b)? {
            return Err("conflict".into());
        }
        Ok(
            json!({"status":"committed","receipt":{"producer":rev,"binding_revision":rev},"data":{"intent":b["intent"]}}),
        )
    })();
    if result.is_err()
        && let Some(path) = b["workload"].as_str()
    {
        workspace::cleanup(state, path.as_ref())?;
    }
    result
}

#[cfg(test)]
mod tests;
