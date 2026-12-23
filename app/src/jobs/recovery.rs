//! Reconcile an interrupted dispatcher under the same project transaction
//! that revokes its grant. Never signal a PID or consume paths from history.
use super::*;

fn identity(file: &File) -> Result<Value> {
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "expected an owner lock file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(json!([meta.dev(), meta.ino()]))
    }
    #[cfg(not(unix))]
    Ok(json!(meta.created()?))
}

pub(super) struct Guard {
    _reopened: File,
    _creator: Option<File>,
}

fn open_lock(path: &Path) -> Result<File> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "worker lock is not a regular file"
    );
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    Ok(opts.read(true).write(true).open(path)?)
}

pub(super) fn lock(dir: &Path, owner: &str, new: bool) -> Result<(Guard, Value)> {
    ensure!(
        owner.len() == 36 && owner.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '-'),
        "invalid worker identity"
    );
    let path = dir.join(format!("{owner}.lock"));
    let creator = new.then(|| File::create_new(&path)).transpose()?;
    // Recovery and resume open the existing pathname. Some shared mounts
    // route create_new through a different lock domain for the same inode.
    let file = open_lock(&path)?;
    let id = identity(&file)?;
    file.try_lock().context("worker is still active")?;
    if let Some(created) = &creator {
        ensure!(
            identity(created)? == id,
            "worker lock replaced during creation"
        );
        match created.try_lock() {
            Ok(()) | Err(std::fs::TryLockError::WouldBlock) => {}
            Err(e) => return Err(e.into()),
        }
    }
    let other = open_lock(&path)?;
    ensure!(
        identity(&other)? == id,
        "worker lock replaced during verification"
    );
    ensure!(
        matches!(other.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        "filesystem does not enforce worker locks"
    );
    Ok((
        Guard {
            _reopened: file,
            _creator: creator,
        },
        id,
    ))
}

// A stored paused status can outlive its coordinator, particularly in a
// restored backup. A free lock cannot authorize a new execution owner.
pub(super) fn require_coordinator(dir: &Path, item: &Value) -> Result<()> {
    let owner = text(item, "id")?;
    ensure!(
        owner.len() == 36 && owner.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '-'),
        "invalid worker identity"
    );
    let path = dir.join(format!("{owner}.lock"));
    ensure!(
        path.symlink_metadata().is_ok_and(|m| m.is_file()),
        "coordinator unavailable, position cannot resume"
    );
    let file = open_lock(&path)?;
    ensure!(
        identity(&file)? == item["worker"]["lock"]
            && matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        "coordinator unavailable, position cannot resume"
    );
    Ok(())
}

pub(super) fn unlock(dir: &Path, owner: &str, lock: &Value) {
    let path = dir.join(format!("{owner}.lock"));
    if path.symlink_metadata().is_ok_and(|m| m.is_file())
        && let Ok(file) = File::open(&path)
        && identity(&file).is_ok_and(|actual| actual == *lock)
    {
        let _ = std::fs::remove_file(path);
    }
}

fn interrupted(c: &Change, item: &mut Value, dispatched: bool) -> Result<()> {
    let id = text(item, "id")?;
    let mut cutoffs = c.cutoffs(id)?;
    let mut sources = vec![];
    for source in item["preview"]["sources"].as_array().into_iter().flatten() {
        let name = text(source, "id")?;
        let last = cutoffs.remove(name).unwrap_or_default();
        let state = if source["available"] == false {
            "unavailable"
        } else if !dispatched {
            "unstarted"
        } else {
            "interrupted"
        };
        sources.push(json!({"id":name,"status":state,"required":source["required"],"coverage":"unknown","confirmed":last,"possible_loss":"unknown tail"}));
    }
    for (name, last) in cutoffs {
        sources.push(json!({"id":name,"status":"interrupted","coverage":"unknown","confirmed":last,"possible_loss":"unknown tail"}));
    }
    item["status"] = json!(if dispatched { "uncertain" } else { "unstarted" });
    item["work"]["state"] = json!("interrupted");
    item["summary"] = json!({"status":item["status"],"coverage":"unknown","sources":sources,
        "execution":{"started":if dispatched{Value::Null}else{json!(false)},"stop_reason":"owner interrupted"}});
    item["cleanup"] = if dispatched {
        json!({"status":"unconfirmed","reason":"target and staging may remain","directory":item["work"]["directory"]})
    } else {
        json!({"status":"not dispatched"})
    };
    if dispatched {
        observer_cleanup(item);
    }
    Ok(())
}

// Only trial slots belong to this coordinator. General knowledge links can
// point at unrelated work and carry no ownership.
pub(super) fn close_trials(c: &Change, item: &Value) -> Result<()> {
    for slot in item["positions"].as_array().into_iter().flatten() {
        if !matches!(slot["status"].as_str(), Some("active" | "preparing")) {
            continue;
        }
        for id in slot["recordings"].as_array().into_iter().flatten() {
            let mut trial = c.get(id.as_str().context("missing trial identity")?)?;
            if trial["status"] == "active"
                && trial["origin"] == "trial"
                && trial["experiment"] == item["id"]
            {
                let dispatched = trial["work"]["state"] != "preparing";
                interrupted(c, &mut trial, dispatched)?;
                c.put(trial)?;
            }
        }
    }
    Ok(())
}

pub fn recover(dir: &Path, c: &Change, owner: &str) -> Result<Value> {
    let mut item = c.get(owner)?;
    let live = workspace::active(&item["status"]);
    let trial_cleanup =
        item["origin"] == "trial" && !live && item["cleanup"]["status"] == "pending";
    ensure!(
        matches!(item["kind"].as_str(), Some("experiment" | "recording"))
            && (trial_cleanup
                || item["origin"] == "local" && (live || item["cleanup"]["status"] == "pending")),
        "not an unsettled local operation"
    );
    let claimed = !live || c.worker_claimed(owner)?;
    // A still-pending worker must claim in a write transaction before it
    // can act. Revocation below wins over a claim waiting behind this one.
    let _guard = if claimed {
        let coordinator = if trial_cleanup {
            text(&item, "experiment")?
        } else {
            owner
        };
        let worker = &c.get(coordinator)?["worker"];
        c.check_worker_lock(worker)?;
        let (guard, lock) = lock(dir, coordinator, false)?;
        ensure!(
            worker["lock"] == lock,
            "worker lock replaced, liveness unknown"
        );
        Some(guard)
    } else {
        None
    };
    if live {
        let dispatched = claimed && item["work"]["state"] != "preparing";
        if item["kind"] == "recording" {
            interrupted(c, &mut item, dispatched)?;
        } else {
            close_trials(c, &item)?;
            item["status"] = json!(if claimed { "uncertain" } else { "unstarted" });
            experiment::settle_positions(&mut item);
        }
        item["recovery"] = json!({"execution":if item["status"]=="uncertain" {"unconfirmed"} else {"not dispatched"},"retry":false,"coverage":"unknown"});
        c.release(owner)?;
    } else {
        item["cleanup"]["status"] = json!("unconfirmed");
        item["cleanup"]["reason"] = json!("cleanup owner interrupted after observation");
    }
    let result = json!({"id":owner,"status":item["status"],"cleanup":item["cleanup"]});
    c.put(item)?;
    Ok(result)
}

// The trace directory belongs to the observer. A later exit notification
// for the launched process can only settle that process's own staging.
pub(super) fn observer_cleanup(item: &mut Value) {
    if let Some(trace) = item["summary"]["execution"]
        .get("instruments_cleanup")
        .cloned()
    {
        if item["cleanup"]["status"] == "released" {
            item["cleanup"]["status"] = trace["status"].clone();
        }
        item["cleanup"]["instruments"] = trace;
    } else if item["status"] == "uncertain"
        && let Some(mut trace) = item["work"].get("instruments").cloned()
    {
        trace["status"] = json!("unconfirmed");
        trace["reason"] = json!("observer and trace staging may remain");
        item["cleanup"]["instruments"] = trace;
    }
}

pub(super) fn close(item: &mut Value, summary: Value) {
    item["status"] = summary["status"].clone();
    item["summary"] = summary;
    if item["kind"] == "recording" {
        let execution = &item["summary"]["execution"];
        item["cleanup"] = if let Some(path) = execution.get("pending_cleanup") {
            json!({"status":"pending","directory":path,"reason":"awaiting owned child exit"})
        } else if !execution["cleanup_error"].is_null() || item["status"] == "uncertain" {
            json!({"status":"unconfirmed","directory":item["work"]["directory"],"reason":execution["cleanup_error"]})
        } else {
            json!({"status":"released"})
        };
        observer_cleanup(item);
    }
    item["work"]["state"] = json!("closed");
}

#[test]
fn trace_retention_survives_pending_target_cleanup() {
    let mut item = json!({"kind":"recording","work":{"instruments":{"directory":"observer"}}});
    let trace = json!({"status":"retained","directory":"observer","size":42});
    close(
        &mut item,
        json!({"status":"stopped","execution":{"pending_cleanup":"target","instruments_cleanup":trace}}),
    );
    assert_eq!(item["cleanup"]["status"], "pending");
    assert_eq!(item["cleanup"]["instruments"], trace);
    item["cleanup"] = json!({"status":"released","directory":"target"});
    observer_cleanup(&mut item);
    assert_eq!(item["cleanup"]["status"], "retained");
    assert_eq!(item["cleanup"]["instruments"], trace);
    close(&mut item, json!({"status":"uncertain"}));
    assert_eq!(item["cleanup"]["instruments"]["status"], "unconfirmed");
    assert_eq!(item["cleanup"]["instruments"]["directory"], "observer");
}
