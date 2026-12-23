use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hunin_project::Project;
use serde_json::{Value, json};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

mod access;
mod catalog;
mod comparisons;
mod delivery;
mod jobs;
mod knowledge;
mod methods;
mod rolling;
mod rolling_window;
mod transfer;
mod workspace;
pub use catalog::catalog;
pub use jobs::{public as redact_inputs, worker};

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key].as_str().with_context(|| format!("missing {key}"))
}
fn quota(args: &Value) -> Result<Option<i64>> {
    args.get("quota_bytes")
        .map(|q| q.as_i64().filter(|n| *n > 0).context("invalid quota"))
        .transpose()
}
fn check_identity(db: &Project, args: &Value) -> Result<()> {
    if let Some(project) = args.get("project") {
        ensure!(*project == db.identity, "project changed");
    }
    Ok(())
}
fn wait(db: &Project, args: &Value, deadline: Instant) -> Result<Value> {
    loop {
        let mut item = db.read(None, |v| workspace::get(v, text(args, "id")?))?;
        if !workspace::active(&item["status"]) {
            return Ok(item);
        }
        if Instant::now() >= deadline {
            item["timed_out"] = json!(true);
            return Ok(item);
        }
        thread::sleep(
            Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

fn heap_history(db: &Project, args: &Value) -> Result<Value> {
    let mut result = hunin_capture::candidates(args)?;
    let id = text(args, "node_heap_recording")?;
    let history = db.read(None, |v| {
        let recording = v.get(id)?;
        let program = &recording["preview"]["binding"]["program"];
        let source = recording["summary"]["sources"]
            .as_array()
            .and_then(|sources| sources.iter().find(|s| s["id"] == "node.memory"))
            .context("recording has no Node memory source")?;
        let inventory = &source["node_heap_inventory"];
        let launched = text(program, "path")?;
        let executable = text(inventory, "executable")?;
        // Windows canonical paths can use an extended-length drive prefix.
        #[cfg(windows)]
        let launched = launched
            .strip_prefix(r"\\?\")
            .filter(|s| s.as_bytes().get(1..3) == Some(b":\\"))
            .unwrap_or(launched);
        ensure!(
            recording["kind"] == "recording"
                && recording["origin"] == "local"
                && program["sha256"].is_string()
                && inventory["fields"].is_array()
                && launched == executable,
            "no V8 field inventory bound to the directly launched Node executable"
        );
        Ok(
            json!({"recording":id,"version":recording["version"],"program":program,
            "status":source["status"],"inventory":inventory,
            "scope":"historical main isolate. availability on the next launch is unknown"}),
        )
    })?;
    result["sources"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|item| item["id"] == "node.memory")
        .context("select node.memory to inspect its recording")?["heap_fields"]["observed"] =
        history;
    Ok(result)
}

fn browser_contexts(db: &mut Project, args: &Value) -> Result<Value> {
    let handle = hunin_project::id();
    let mut probe = None;
    let (receipt, _) = db.submit("browser_contexts", args, |c| {
        probe = Some(hunin_capture::BrowserInspection::prepare(args)?);
        c.put(json!({"id":handle,"kind":"inspection","status":"uncertain",
            "title":format!("Chromium page · PID {}",args["pid"]),
            "request":args["request"],"pid":args["pid"],"lifetime":args["lifetime"],
            "page":args["page"],"port":args["port"],"loader":args["loader"],
            "workers":args["workers"]==true}))?;
        Ok(json!({"id":handle,"status":"accepted"}))
    })?;
    // A lost reply or interrupted probe is never a reason to attach again.
    if let Some(probe) = probe {
        let result = probe.run().and_then(|report| {
            db.change(|c| {
                let mut item = c.get(&handle)?;
                item["status"] = json!("complete");
                item["result"] = report;
                c.put(item)
            })
        });
        if let Err(e) = result {
            db.finalize(|c| {
                let mut item = c.get(&handle)?;
                item["status"] = json!("failed");
                item["reason"] = json!(e.to_string());
                c.put(item)
            })?;
        }
    }
    db.read(None, |v| v.get(text(&receipt, "id")?))
}

pub fn run(dir: &Path, op: &str, args: Value) -> Result<Value> {
    let effect = catalog::validate(op, &args)?;
    ensure!(
        permitted(effect) && (op != "remove_preview" || permitted("remove")),
        "operation unavailable"
    );
    let scope = access::Scope::load()?;
    if let Some(policy) = &scope {
        policy.authorize(op, &args)?;
    }
    if op == "init" {
        ensure!(
            args.get("project").is_none(),
            "initialization creates a fresh identity"
        );
        let db = Project::init(dir, quota(&args)?)?;
        return db.read(None, |v| {
            Ok(json!({"project":v.project,"revision":v.revision,"status":"created"}))
        });
    }
    if scope.is_none() && args.get("project").is_none() {
        match op {
            "inspect" => return workspace::inspect(&args),
            "read_inspection" => return workspace::read_inspection(&args),
            "discover" if args.get("node_heap_recording").is_none() => {
                return hunin_capture::candidates(&args);
            }
            "sdk" => return hunin_capture::sdk(text(&args, "language")?),
            _ => {}
        }
    }
    let deadline = (op == "wait").then(|| {
        Instant::now()
            + Duration::from_millis(args["timeout_ms"].as_u64().unwrap_or(5000).min(60000))
    });
    let mut db = match deadline {
        Some(end) => Project::observe_until(dir, end),
        None => Project::open(dir, effect != "read"),
    }
    .with_context(|| {
        if dir.join("project.sqlite").exists() {
            format!("open project {}", dir.display())
        } else {
            format!(
                "open project {}. use init to create a new project",
                dir.display()
            )
        }
    })?;
    check_identity(&db, &args)?;
    if let Some(policy) = &scope {
        policy.check_project(&db)?;
        if op == "contribute" {
            // The project may have waited for another writer. Check the host
            // grant inside the transaction and on retries returning a receipt.
            let (result, _) = db.submit(op, &args, |c| {
                policy.recheck()?;
                let result = delivery::contribute(c, &args)?;
                policy.recheck()?;
                Ok(result)
            })?;
            policy.recheck()?;
            return Ok(result);
        }
        ensure!(effect == "read", "operation unavailable");
    }
    if effect == "read" {
        let mut out = match op {
            "discover" if args.get("node_heap_recording").is_some() => heap_history(&db, &args)?,
            "discover" => hunin_capture::candidates(&args)?,
            "sdk" => hunin_capture::sdk(text(&args, "language")?)?,
            "inspect" => workspace::inspect(&args)?,
            "read_inspection" => workspace::read_inspection(&args)?,
            "preview" => jobs::preview(&args["plan"])?,
            "schedule" => db.read(None, |v| Ok(jobs::public(&methods::review(v, &args)?.1)))?,
            "compare" => hunin_experiments::compare(
                args["a"].as_array().unwrap(),
                args["b"].as_array().unwrap(),
                &args["method"],
            )?,
            "wait" => wait(
                &db,
                &args,
                deadline.context("missing observation deadline")?,
            )?,
            "monitor" => rolling_window::freshness(
                db.monitor(text(&args, "id")?)?
                    .context("no live monitoring data")?,
                hunin_capture::host_monotonic_ns(),
            ),
            _ => db.read(args["revision"].as_str(), |v| {
                let mut answer = workspace::browse(v, op, &args, scope.as_ref())?;
                if answer.get("revision").is_none() && op != "remove_preview" {
                    answer["revision"] = json!(v.revision);
                }
                Ok(answer)
            })?,
        };
        if let Some(policy) = scope {
            policy.recheck()?;
        }
        out["project"] = json!(db.identity);
        return Ok(out);
    }
    match op {
        "record" | "experiment" => jobs::submit(&mut db, dir, op, &args),
        "export" => transfer::export(&mut db, &args),
        "browser_contexts" => browser_contexts(&mut db, &args),
        _ => Ok(db
            .submit(op, &args, |c| match op {
                "import" => workspace::import(c, &args),
                "save_inspection" => workspace::save_inspection(c, &args),
                "restore" => transfer::restore(c, &args),
                "contribute" => delivery::contribute(c, &args),
                "save_comparison" => comparisons::save(c, &args),
                "save_method" => methods::save(c, &args),
                "save" => workspace::save(c, &args),
                "save_reevaluation" => workspace::save_reevaluation(c, &args),
                "knowledge" => knowledge::write(c, &args),
                "investigate" => knowledge::investigate(c, &args),
                "resume" => jobs::resume(dir, c, &args),
                "signal" => jobs::external::signal(c, &args),
                "control" => rolling::control(c, &args),
                "remove" => c.remove(text(&args, "id")?, &args["preview"]),
                "quota" => c.set_quota(quota(&args)?),
                "recover" => jobs::recover(dir, c, text(&args, "id")?),
                _ => bail!("unsupported request"),
            })?
            .0),
    }
}

/// Host-side client cache invalidation. This is not a bearer credential.
pub fn client_scope() -> Result<Option<String>> {
    Ok(access::Scope::load()?.map(|s| s.fingerprint))
}

fn permitted(effect: &str) -> bool {
    let Some(grants) = std::env::var_os("HUNIN_PERMISSIONS") else {
        return true;
    };
    let Some(text) = grants.to_str() else {
        return false;
    };
    let enabled = |category: &str| text.split(',').any(|s| s.trim() == category);
    enabled(effect) && (effect != "remove" || enabled("read"))
}

pub fn client_catalog() -> Result<Value> {
    let scope = access::Scope::load()?;
    let mut result = catalog();
    result
        .as_array_mut()
        .context("invalid operation catalog")?
        .retain_mut(|entry| {
            let effect = entry["effect"].as_str().unwrap_or_default();
            let name = entry["name"].as_str().unwrap_or_default();
            let allowed = permitted(effect)
                && (name != "remove_preview" || permitted("remove"))
                && scope.as_ref().is_none_or(|policy| policy.permits(name));
            if allowed
                && name == "contribute"
                && let Some(policy) = &scope
            {
                policy.describe_publisher(entry);
            }
            allowed
        });
    Ok(result)
}
