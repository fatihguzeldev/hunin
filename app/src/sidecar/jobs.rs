//! A stdio session is a client. A separate owner keeps process handles alive
//! through EOF. Only the durable admission token can start an owner.
use super::{Result, State, execution::Execution, host::Config, text};
use hunin_core::{
    knowledge::Store,
    project::{Project, ProjectBinding},
};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn wait(s: &State, id: &str, ms: u64) -> Result<Option<Value>> {
    let deadline = Instant::now() + Duration::from_millis(ms.min(2000));
    loop {
        let v = s.receipt(id)?;
        if Instant::now() >= deadline
            || !v
                .as_ref()
                .is_some_and(|v| matches!(v["status"].as_str(), Some("pending" | "accepted")))
        {
            return Ok(v);
        }
        thread::sleep(Duration::from_millis(10))
    }
}
fn spawn(path: &Path, s: &State, a: &Value, queued: Option<&Value>) -> Result<()> {
    let id = text(a, "request_id")?;
    let token = Project::new_id()?;
    let mut cmd = Command::new(std::env::current_exe()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .arg("__hunin_owner")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let pid = child.id();
    let mut pipe = child.stdin.take().ok_or("owner pipe")?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    // The child cannot claim dispatch before the recorded identity and token agree.
    let worker = hunin_platforms::process::inspect_identity(pid)?;
    if !s.try_put(
        "dispatch",
        id,
        &json!({"token":token,"args":a,"worker":worker}),
    )? {
        return Err("busy".into());
    }
    if let Some(answer) = queued {
        s.record(id, answer)?;
    }
    pipe.write_all(
        json!({"project":a["project"],"request_id":id,"token":token})
            .to_string()
            .as_bytes(),
    )?;
    Ok(())
}

pub fn submit(path: &Path, s: &State, a: &Value) -> Result<Value> {
    let id = text(a, "request_id")?;
    let mut answer = json!({"status":"accepted","receipt":{"request_id":id},"phase":"queued"});
    if let Some(trials) = a["intent"]["trials"].as_array() {
        let mut keys = vec![];
        for t in trials {
            let key = text(t, "request_id")?;
            keys.push(key);
        }

        answer["receipt"]["coordination"] = json!(id);
        answer["data"] = json!({"trials":keys});
    }
    if spawn(path, s, a, Some(&answer)).is_err() {
        answer["status"] = json!("uncertain");
        answer["phase"] = json!("owner_unconfirmed");
        s.record(id, &answer)?;
    }
    Ok(wait(s, id, a["wait_ms"].as_u64().unwrap_or(0))?.unwrap_or(answer))
}

fn unsuccessful(v: &Value) -> bool {
    match v {
        Value::Array(items) => items.iter().any(unsuccessful),
        Value::Object(fields) => fields.iter().any(|(k, x)| match k.as_str() {
            "conflict" | "disputed" => *x == true,
            "verdict" | "outcome" | "result" if x.is_string() => matches!(
                x.as_str(),
                Some("missing" | "failed" | "disputed" | "incomplete")
            ),
            _ => unsuccessful(x),
        }),
        _ => false,
    }
}
fn success(r: &Value) -> bool {
    r["status"] == "terminal"
        && r["phase"] == "succeeded"
        && r["data"]["collection_complete"] != false
        && r["data"]["cleanup_pending"] != true
        && r["checks"]["status"] != "unavailable"
        && !unsuccessful(&r["checks"])
        && r["checks"]["outputs"]["schemas"]
            .as_object()
            .is_none_or(|o| o.values().all(|s| s["complete"] == true))
}
pub fn progress(s: &State, id: &str) -> Result<Value> {
    let a = s.get("group", id)?.ok_or("group not found")?;
    let mut trials = vec![];
    for child in a["intent"]["trials"].as_array().ok_or("trials")? {
        let key = text(child, "request_id")?;
        let result = s.receipt(key)?.ok_or("missing reservation")?;
        trials.push(json!({"request_id":key,"run":result["receipt"]["run"],"phase":result["phase"],"status":result["status"]}));
    }
    let mut answer = s.receipt(id)?.ok_or("group not found")?;
    answer["data"] = json!({"trials":trials});
    Ok(answer)
}

pub fn control(path: &Path, s: &State, a: &Value) -> Result<Value> {
    let id = text(a, "coordination")?;
    let submitted = s.get("group", id)?.ok_or("group not found")?;
    if a["action"] == "stop_admission" {
        s.put("stop", id, &json!(true))?;
    } else {
        let prior = s.receipt(id)?.ok_or("unknown coordination")?;
        if prior["phase"] != "stopped" && prior["status"] != "uncertain" {
            return Err("busy".into());
        }
        let trials = submitted["intent"]["trials"].as_array().ok_or("trials")?;
        let mut remaining = false;
        for t in trials {
            let r = s
                .receipt(text(t, "request_id")?)?
                .ok_or("missing reservation")?;
            if r["phase"] == "unstarted" {
                remaining = true
            } else if !success(&r) || remaining {
                return Err("conflict: unresolved or failed trial".into());
            }
        }
        if !remaining {
            return Err("conflict: no unstarted trials".into());
        }
        if s.get("stop", id)?.is_some() {
            s.remove("stop", id)?
        }
        spawn(path, s, &submitted, None)?;
    }
    Ok(json!({"status":"committed","receipt":{"coordination":id,"action":a["action"]}}))
}

fn single(path: &Path, s: &State, store: &Store, a: &Value) -> Result<Value> {
    let config = Config::load(path)?;
    config.authorize("hunin_measure", a)?;
    if config.select(a)? != store.project().binding()
        || Project::discover_binding(&config.data_root, store.project().id())?
            != store.project().binding()
    {
        return Err("stale_binding".into());
    }
    let execution = Execution {
        config: &config,
        store,
        state: Some(s),
    };
    let _lease = a["intent"]["binding_revision"]
        .as_str()
        .map(|id| s.binding_lease(id, false))
        .transpose()?;
    execution.run(a)
}

fn group(path: &Path, s: &State, store: &Store, a: &Value) -> Result<Value> {
    let id = text(a, "request_id")?;
    let mut answer =
        json!({"status":"pending","receipt":{"request_id":id,"coordination":id},"phase":"running"});
    s.record(id, &answer)?;
    for t in a["intent"]["trials"].as_array().ok_or("trials")? {
        let key = text(t, "request_id")?;
        let prior = s.receipt(key)?.ok_or("missing trial")?;
        if success(&prior) {
            continue;
        }
        if prior["phase"] != "unstarted" {
            return Err("unresolved child".into());
        }
        let mut trial = t.clone();
        trial["project"] = a["project"].clone();
        let cfg = Config::load(path)?;
        if !cfg.permits("hunin_measure", "ordered")
            || cfg.authorize("hunin_measure", &trial).is_err()
            || !s.admit(id, key)?
        {
            answer["phase"] = json!("stopped");
            return Ok(answer);
        }
        let mut r = single(path, s, store, &trial).unwrap_or_else(super::error);
        r["receipt"]["coordination"] = json!(id);
        r["receipt"]["request_id"] = json!(key);
        s.record(key, &r)?;
        if !success(&r) {
            answer["status"] = json!(if r["status"] == "uncertain" {
                "uncertain"
            } else {
                "terminal"
            });
            answer["phase"] = json!("stopped");
            return Ok(answer);
        }
    }
    answer["status"] = json!("terminal");
    answer["phase"] = json!("succeeded");
    Ok(answer)
}

pub fn owner(path: &Path) -> Result<()> {
    let token: Value = serde_json::from_reader(std::io::stdin().lock())?;
    let config = Config::load(path)?;
    let b: ProjectBinding = config.select(&token)?;
    let s = State::writer(&config.data_root, Some(&b))?;
    let id = text(&token, "request_id")?;
    let message = s.get("dispatch", id)?.ok_or("no pending admission")?;
    let worker: hunin_platforms::ProcessInstance =
        serde_json::from_value(message["worker"].clone())?;
    if message["token"] != token["token"]
        || !worker.same_instance(&hunin_platforms::process::inspect_identity(
            std::process::id(),
        )?)
    {
        return Err("denied".into());
    }
    let a = &message["args"];
    let lock = s.owner_path(id)?;
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)?;
    // A receipt reader may already hold a shared lock during the handoff.
    file.lock()?;
    if s.get("dispatch", id)?.as_ref() != Some(&message) {
        return Err("stale admission".into());
    }
    s.remove("dispatch", id)?;
    let r = (|| -> Result<Value> {
        let store = Store::new(Project::open_bound(&config.data_root, &b)?);
        if a["intent"]["kind"] == "ordered" {
            group(path, &s, &store, a)
        } else {
            single(path, &s, &store, a)
        }
    })();
    let mut answer = r.unwrap_or_else(super::error);
    answer["receipt"]["request_id"] = json!(id);
    s.record(id, &answer)?;
    drop(file);
    let _ = std::fs::remove_file(lock);
    Ok(())
}
