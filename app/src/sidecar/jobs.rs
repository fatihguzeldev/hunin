//! a stdio session is a client. a separate owner keeps process handles alive
//! through eof. only the durable admission token can start an owner.
mod ordered;
pub(super) mod profile;

use super::{Result, State, execution::Execution, host::Config, state::Admission, text};
use hunin_core::{
    knowledge::Store,
    project::{Project, ProjectBinding},
};
pub use ordered::success;
pub(super) use ordered::{control, progress};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn wait(s: &State, id: &str, ms: u64) -> Result<Option<Value>> {
    wait_for(s, id, ms, false)
}

fn wait_for(s: &State, id: &str, ms: u64, exit: bool) -> Result<Option<Value>> {
    let deadline = Instant::now() + Duration::from_millis(ms.min(super::tools::MAX_WAIT_MS));
    loop {
        let v = s.receipt(id)?;
        if Instant::now() >= deadline
            || (exit && v.as_ref().is_some_and(|v| v["phase"] == "finalizing"))
            || !v
                .as_ref()
                .is_some_and(|v| matches!(v["status"].as_str(), Some("pending" | "accepted")))
        {
            return Ok(v);
        }
        thread::sleep(Duration::from_millis(10))
    }
}
fn spawn(host: &super::Server, s: &State, a: &Value, admission: Admission<'_>) -> Result<()> {
    let id = text(a, "request_id")?;
    let token = Project::new_id()?;
    let mut cmd = Command::new(&host.worker);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // a terminal interrupt abandons a wait, not an accepted measurement.
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    let mut child = cmd
        .arg("__hunin_owner")
        .args(&host.path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let pid = child.id();
    let mut pipe = child.stdin.take().ok_or("owner pipe")?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    // the child cannot claim dispatch before the recorded identity and token agree.
    let worker = hunin_platforms::process::inspect_identity(pid)?;
    s.queue(
        id,
        &json!({"token":token,"args":a,"worker":worker}),
        admission,
    )?;
    pipe.write_all(
        json!({"project":a["project"],"request_id":id,"token":token})
            .to_string()
            .as_bytes(),
    )?;
    Ok(())
}

pub fn submit(host: &super::Server, s: &State, a: &Value) -> Result<Value> {
    let id = text(a, "request_id")?;
    let mut answer = json!({"status":"accepted","receipt":{"request_id":id},"phase":"queued"});
    if a["intent"]["kind"] == "profile" {
        answer["receipt"] = profile::receipt(a);
    }
    if let Some(trials) = a["intent"]["trials"].as_array() {
        let mut keys = vec![];
        for t in trials {
            let key = text(t, "request_id")?;
            keys.push(key);
        }

        answer["receipt"]["coordination"] = json!(id);
        answer["data"] = json!({"trials":keys});
    }
    if spawn(host, s, a, Admission::Start(&answer)).is_err() {
        answer["status"] = json!("uncertain");
        answer["phase"] = json!("owner_unconfirmed");
        s.record(id, &answer)?;
    }
    Ok(wait_for(s, id, a["wait_ms"].as_u64().unwrap_or(0), true)?.unwrap_or(answer))
}

fn single(path: Option<&Path>, s: &State, store: &Store, a: &Value) -> Result<Value> {
    let config = Config::load(path)?;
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

pub fn owner(path: Option<&Path>) -> Result<()> {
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
    // a receipt reader may already hold a shared lock during the handoff.
    file.lock()?;
    if s.get("dispatch", id)?.as_ref() != Some(&message) {
        return Err("stale admission".into());
    }
    s.remove("dispatch", id)?;
    let is_profile = a["intent"]["kind"] == "profile";
    // publish the terminal receipt and release ownership before draining the index.
    let mut writer = None;
    let r = (|| -> Result<Value> {
        if is_profile {
            return profile::run(&Project::open_read_only(&config.data_root, &b)?, &s, a);
        }
        let store =
            writer.insert(Store::new(Project::open_bound(&config.data_root, &b)?).with_indexer()?);
        if a["intent"]["kind"] == "ordered" {
            ordered::run(path, &s, store, a)
        } else {
            single(path, &s, store, a)
        }
    })();
    let mut answer = r.unwrap_or_else(super::error);
    answer["receipt"]["request_id"] = json!(id);
    if is_profile {
        answer["receipt"] = profile::receipt(a);
        if !s.profile_step(id, &answer)? {
            answer = json!({"status":"terminal","phase":"cancelled","receipt":profile::receipt(a)});
            s.record(id, &answer)?;
        }
    } else {
        s.record(id, &answer)?;
    }
    drop(file);
    // a resumed owner may already be waiting on this same file.
    if a["intent"]["kind"] != "ordered"
        || matches!(answer["status"].as_str(), Some("terminal" | "error"))
    {
        let _ = std::fs::remove_file(lock);
    }
    Ok(())
}
