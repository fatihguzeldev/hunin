//! A submitted request owns at most one worker. The request receipt never
//! contains the private dispatch grant or raw environment supplied to a run.
mod experiment;
mod recovery;
pub use recovery::recover;
pub(crate) mod external;
use super::*;
use crate::rolling::Buffer;
use hunin_project::{Change, id};
use std::{
    cell::{Cell, RefCell},
    fs::{File, OpenOptions},
    io::Write,
    process::{Command, Stdio},
    thread,
};

pub fn public(input: &Value) -> Value {
    let mut out = input.clone();
    if let Some(obj) = out.as_object_mut() {
        let hidden = obj
            .get("redact_args")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(args) = obj.get_mut("argv").and_then(Value::as_array_mut) {
            let mut hide_next = false;
            for (index, value) in args.iter_mut().enumerate().skip(1) {
                let arg = value.as_str().unwrap_or_default();
                let option = arg
                    .split('=')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let sensitive = matches!(
                    option.as_str(),
                    "--password"
                        | "--token"
                        | "--api-key"
                        | "--access-token"
                        | "--secret"
                        | "--client-secret"
                        | "--authorization"
                );
                let redact =
                    hide_next || hidden.contains(&json!(index)) || (sensitive && arg.contains('='));
                hide_next = sensitive && !arg.contains('=');
                if redact {
                    *value = json!("[redacted]");
                }
            }
        }
        for key in ["env", "stdin"] {
            if obj.contains_key(key) {
                obj.insert(key.into(), json!("[redacted]"));
            }
        }
        for value in obj.values_mut() {
            if value.is_object() || value.is_array() {
                *value = public(value)
            }
        }
    } else if let Some(list) = out.as_array_mut() {
        for child in list {
            if child.is_object() {
                *child = public(child);
            }
        }
    }
    out
}

pub fn preview(plan: &Value) -> Result<Value> {
    let mut preview = hunin_capture::preview(plan)?;
    if let Some(spec) = plan.get("rolling") {
        let mut buffer = Buffer::new(spec)?;
        buffer.configure(&preview);
        ensure!(
            preview["sources"]
                .as_array()
                .context("missing sources")?
                .iter()
                .all(|s| s["delivery"] != "exit"),
            "exit-only sources require an ordinary recording"
        );
        preview["rolling"] = buffer.monitor();
    }
    Ok(preview)
}

pub fn schedule(method: &Value) -> Result<Value> {
    let mut schedule = hunin_experiments::schedule(method)?;
    let trials = schedule["trials"]
        .as_array_mut()
        .context("missing trials")?;
    ensure!(
        !trials.is_empty() && trials.len() <= 4096,
        "expected 1 to 4096 trials"
    );
    for trial in trials {
        let plan = &trial["plan"];
        ensure!(
            plan.get("rolling").is_none(),
            "save rolling observations separately before comparison"
        );
        let prepared = preview(plan)?;
        ensure!(
            prepared["admissible"] == true,
            "required source unavailable in trial {}",
            trial["position"]
        );
        let passes = prepared["effects"]["passes"]
            .as_u64()
            .context("unknown device execution budget")?;
        ensure!(
            passes == 1 + trial["replays"].as_u64().context("invalid replay count")?,
            "declare one replay for every additional authorized device pass"
        );
        trial["preview"] = prepared;
        if let Some(phases) = trial["preparation"]["phases"].as_array() {
            let mut bound = phases.clone();
            for phase in &mut bound {
                let checked = preview(&phase["plan"])?;
                ensure!(
                    checked["admissible"] == true && checked["effects"]["gpu"].is_null(),
                    "unavailable or replaying preparation command"
                );
                phase["preview"] = checked;
            }
            trial["preparation"]["phases"] = json!(bound);
        }
    }
    let trials = schedule["trials"].as_array().context("missing trials")?;
    for trial in trials {
        if let Some(owner) = trial["warmed_by"].as_u64() {
            let before = &trials[owner as usize]["preview"]["binding"];
            ensure!(
                trial["preview"]["binding"] == *before,
                "shared warmup target or inputs changed during review"
            );
        }
        if let Some(owner) = trial["prepared_by"].as_u64() {
            let origin = &trials[owner as usize];
            if origin["preparation"]["scope"] == "target" {
                let before = &origin["preview"]["binding"];
                let now = &trial["preview"]["binding"];
                ensure!(
                    before["target"] == now["target"] && before["inputs"] == now["inputs"],
                    "prepared target or inputs changed during review"
                );
            }
        }
    }
    Ok(schedule)
}

// Only the original live coordinator can consume this request. A restored
// database, a new client, or a new worker cannot redispatch a position.
pub fn resume(dir: &Path, c: &Change, args: &Value) -> Result<Value> {
    let owner = text(args, "id")?;
    let mut item = c.get(owner)?;
    ensure!(
        item["kind"] == "experiment"
            && item["origin"] == "local"
            && item["status"] == "paused"
            && item["admission"] == "pause"
            && item["version"] == args["expected_version"],
        "no matching paused experiment"
    );
    ensure!(c.control(owner)?.is_none(), "pending control");
    let position = usize::try_from(item["next"].as_u64().context("missing next position")?)?;
    let slot = &item["positions"][position];
    ensure!(
        slot["status"] == "unstarted"
            && slot["recordings"].as_array().is_some_and(Vec::is_empty)
            && c.worker_claimed(owner)?,
        "position is not confirmed unstarted"
    );
    c.check_position(owner, position)?;
    c.check_worker_lock(&item["worker"])?;
    recovery::require_coordinator(dir, &item)?;
    item["admission"] = json!("resume");
    item["admission_request"] = args["request"].clone();
    c.put(item)?;
    Ok(json!({"id":owner,"status":"requested","action":"resume"}))
}

pub fn submit(db: &mut Project, dir: &Path, op: &str, args: &Value) -> Result<Value> {
    let owner = id();
    let secret = id();
    let mut payload = Value::Null;
    let (receipt,fresh)=db.submit(op,args,|c|{
        let experiment=op=="experiment";
        let (method,reviewed)=if experiment{methods::review(c,args)?}else{
            let review=preview(&args["plan"])?;
            ensure!(review["admissible"]==true,"required source unavailable, inspect preview");
            (Value::Null,review)
        };
        let mut visible=public(&reviewed);
        visible["project"]=json!(c.project);
        if let Some(expect)=args.get("preview"){
            ensure!(experiment::honors_review(expect,&visible,experiment),"reviewed inputs or selected project changed");
        }
        let kind=if experiment{"experiment"}else{"recording"};
        c.reserve(&owner,&secret)?;
        let mut item = json!({"id":owner,"kind":kind,"origin":"local","plan":public(&args["plan"]),"method":public(&method),"request":args["request"],"preview":visible,"status":"accepted","links":[]});
        if experiment {
            item["positions"]=Value::Array(reviewed["trials"].as_array().unwrap().iter().map(|t|
                json!({"id":id(),"position":t["position"],"case":t["case"],"status":"unstarted","recordings":[]})).collect());
        }
        if let Some(key) = reviewed["method_reference"]["id"].as_str(){
            item["links"]=json!([key]);
            item["versions"]=json!({(key):reviewed["method_reference"]["version"]});
        }
        c.put(item)?;
        payload=json!({"directory":dir.canonicalize()?,"project":c.project,"owner":owner,"secret":secret,"plan":args["plan"],"review":reviewed,"experiment":experiment});
        Ok(json!({"id":owner,"status":"accepted"}))
    })?;
    if fresh && let Err(e) = spawn(payload) {
        bail!(
            "request accepted as {owner}, worker dispatch unconfirmed ({e}). look up status before recovery"
        );
    }
    Ok(receipt)
}

fn spawn(payload: Value) -> Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .arg("__worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut pipe = child.stdin.take().context("worker pipe unavailable")?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    pipe.write_all(&serde_json::to_vec(&payload)?)?;
    Ok(())
}

pub fn worker() -> Result<()> {
    let input: Value = serde_json::from_reader(std::io::stdin().lock())?;
    let owner = text(&input, "owner")?;
    let secret = text(&input, "secret")?;
    let dir = Path::new(text(&input, "directory")?);
    let mut db = Project::open(dir, true)?;
    ensure!(db.identity == input["project"], "project changed");
    let (guard, lock) = recovery::lock(dir, owner, true)?;
    db.change(|c| {
        c.claim(owner, secret)?;
        let mut item = c.get(owner)?;
        item["status"] = json!("active");
        item["worker"] = json!({"pid":std::process::id(),"lock":lock,"lock_reopened":true});
        item["work"] = json!({"state":"preparing"});
        c.put(item)?;
        Ok(())
    })?;
    let (cleanup, reports) = std::sync::mpsc::channel();
    let worker = Worker {
        cleanup,
        db: RefCell::new(db),
        owner,
        secret,
    };
    let result = if input["experiment"] == true {
        worker.experiment(&input["review"])
    } else {
        worker.record(owner, &input["plan"], &input["review"], None, None)
    };
    let outcome = result.unwrap_or_else(
        |error| json!({"status":"uncertain","error":format!("{error:#}"),"coverage":"unknown"}),
    );
    worker.db.borrow_mut().finalize(|c| {
        c.authorized(owner, secret)?;
        let mut item = c.get(owner)?;
        recovery::close_trials(c, &item)?;
        recovery::close(&mut item, outcome);
        experiment::settle_positions(&mut item);
        c.put(item)?;
        c.release(owner)
    })?;
    drop(worker.cleanup);
    for (recording, report) in reports {
        worker.db.borrow_mut().finalize(|c| {
            let mut item = c.get(&recording)?;
            ensure!(
                c.get(owner)?["worker"]["lock"] == lock
                    && (recording == owner || item["experiment"] == owner)
                    && item["cleanup"]["status"] == "pending"
                    && item["cleanup"]["directory"] == report["directory"],
                "stale cleanup authority"
            );
            item["cleanup"] = report;
            recovery::observer_cleanup(&mut item);
            c.put(item)?;
            Ok(())
        })?;
    }
    drop(guard);
    recovery::unlock(dir, owner, &lock);
    Ok(())
}

struct Worker<'a> {
    cleanup: std::sync::mpsc::Sender<(String, Value)>,
    db: RefCell<Project>,
    owner: &'a str,
    secret: &'a str,
}

impl Worker<'_> {
    fn publish(
        &self,
        recording: &str,
        source: &str,
        rows: &[Value],
        waiting: Option<&Value>,
    ) -> Result<()> {
        let row = rows.first().context("empty capture delivery")?;
        let decoded = self.db.borrow_mut().change(|c| {
            c.authorized(self.owner, self.secret)?;
            if let Some(original) = row.get("artifact") {
                ensure!(rows.len() == 1, "original mixed with observations");
                let bytes = STANDARD.decode(text(original, "base64")?)?;
                if original["raw_only"] == true {
                    c.retain(recording, source, text(original, "format")?, &bytes)?;
                    return Ok(None);
                }
                let info = workspace::artifact(
                    c,
                    recording,
                    source,
                    text(original, "format")?,
                    &bytes,
                    original.get("bindings"),
                )?;
                return Ok(Some(info));
            }
            let generation = row["source_generation"].as_str().unwrap_or(recording);
            c.publish(recording, source, generation, &id(), rows, None)?;
            if let Some(spec) = waiting {
                self.waiting(c, recording, spec)?;
            }
            Ok(None)
        })?;
        if let Some(info) = decoded {
            ensure!(
                info["interpretation"] == "complete",
                "original retained, interpretation incomplete: {}",
                info["reason"]
            );
        }
        Ok(())
    }

    fn control(
        &self,
        mut buffer: Option<&mut Buffer>,
        recording: Option<&str>,
    ) -> Result<Option<String>> {
        let mut db = self.db.borrow_mut();
        for _ in 0..1024 {
            let Some(cmd) = db.read(None, |v| {
                v.authorized(self.owner, self.secret)?;
                v.control(self.owner)
            })?
            else {
                return Ok(None);
            };
            let action = text(&cmd, "action")?.to_owned();
            if action == "cancel" {
                let matches = recording.is_some() && recording == cmd["trial"].as_str();
                db.finalize(|c| {
                    c.authorized(self.owner, self.secret)?;
                    c.settle(
                        self.owner,
                        cmd,
                        json!({"status":if matches{"delivered"}else{"refused"},"action":action}),
                    )
                })?;
                if matches {
                    return Ok(Some("terminate".into()));
                }
                continue;
            }
            if matches!(action.as_str(), "add_source" | "remove_source") {
                return Ok(Some(serde_json::to_string(&cmd)?));
            }
            if action == "save" {
                let saved = buffer
                    .as_deref_mut()
                    .context("no rolling session")
                    .and_then(|b| b.save(&mut db, self.owner, self.secret, &cmd));
                if let Err(error) = saved {
                    db.finalize(|c| {
                        c.authorized(self.owner, self.secret)?;
                        c.settle(
                            self.owner,
                            cmd,
                            json!({"status":"failed","reason":error.to_string()}),
                        )
                    })?;
                }
                continue;
            }
            db.finalize(|c| {
                c.authorized(self.owner, self.secret)?;
                c.settle(
                    self.owner,
                    cmd,
                    json!({"status":"delivered","action":action}),
                )
            })?;
            return Ok(Some(action));
        }
        anyhow::bail!("control backlog exceeded before dispatch")
    }

    fn record(
        &self,
        recording: &str,
        plan: &Value,
        review: &Value,
        deadline: Option<Instant>,
        external: Option<&Value>,
    ) -> Result<Value> {
        let announced = Cell::new(false);
        let monitor_dirty = Cell::new(false);
        let initial = Instant::now();
        let buffer = RefCell::new(plan.get("rolling").map(Buffer::new).transpose()?);
        if let Some(b) = buffer.borrow_mut().as_mut() {
            b.configure(review);
            self.db
                .borrow()
                .update_monitor(self.owner, self.secret, &b.monitor())?;
        }
        let persist = |source: &str, rows: &[Value]| {
            let waiting = external.filter(|_| source == "process" && !announced.get());
            self.publish(recording, source, rows, waiting)?;
            if waiting.is_some() {
                announced.set(true);
            }
            Ok(())
        };
        hunin_capture::record_with_batches(
            plan,
            review,
            deadline,
            Some(&mut |source, rows| persist(source, rows)),
            &mut |source, row| {
                if source == "@control" {
                    self.db.borrow_mut().finalize(|c| {
                        c.authorized(self.owner, self.secret)?;
                        let pending = c.control(self.owner)?.context("no pending control")?;
                        for key in ["id", "action", "source"] {
                            ensure!(pending[key] == row[key], "unexpected control response");
                        }
                        c.settle(self.owner, pending, row.clone())
                    })?;
                    if let Some(b) = buffer.borrow_mut().as_mut() {
                        b.change(&row);
                        self.db
                            .borrow()
                            .update_monitor(self.owner, self.secret, &b.monitor())?;
                    }
                    return Ok(());
                }
                if let Some(b) = buffer.borrow_mut().as_mut() {
                    b.push(source, row)?;
                    b.check_coverage(&mut self.db.borrow_mut(), self.owner, self.secret)?;
                    monitor_dirty.set(true);
                    Ok(())
                } else {
                    persist(source, std::slice::from_ref(&row))
                }
            },
            &mut || {
                let mut buffer = buffer.borrow_mut();
                // Publish the latest window once per poll, before processing
                // saves. Each row still gets its own eviction and late check.
                if monitor_dirty.replace(false)
                    && let Some(b) = buffer.as_ref()
                {
                    self.db
                        .borrow()
                        .update_monitor(self.owner, self.secret, &b.monitor())?;
                }
                let cmd = self.control(buffer.as_mut(), Some(recording))?;
                if cmd.is_none() && deadline.is_some_and(|d| Instant::now() >= d) {
                    return Ok(Some("stop".into()));
                }
                if cmd.is_none()
                    && let Some(spec) = external
                {
                    if announced.get() {
                        return self.boundary(recording);
                    }
                    if initial.elapsed()
                        >= Duration::from_millis(spec["timeout_ms"].as_u64().unwrap())
                    {
                        return Ok(Some("stop".into()));
                    }
                }
                Ok(cmd)
            },
            &mut |event| {
                use hunin_capture::Lifecycle;
                if let Lifecycle::Pending(job) = event {
                    let complete = self.cleanup.clone();
                    let id = recording.to_owned();
                    thread::spawn(move || {
                        let _ = complete.send((id, job.wait()));
                    });
                    return Ok(());
                }
                self.db.borrow_mut().change(|c| {
                    c.authorized(self.owner, self.secret)?;
                    let mut item = c.get(recording)?;
                    if matches!(event, Lifecycle::Dispatch(_) | Lifecycle::Releasing)
                        && c.control(self.owner)?.is_some()
                    {
                        bail!(hunin_capture::ControlQueued);
                    }
                    match event {
                        Lifecycle::Dispatch(work) => item["work"] = work,
                        Lifecycle::Releasing => {
                            item["work"]["release_authorized_at"] = json!(c.revision);
                        }
                        Lifecycle::Observing(target) => item["work"]
                            .as_object_mut()
                            .context("missing work")?
                            .extend(target.as_object().unwrap().clone()),
                        _ => unreachable!(),
                    }
                    c.put(item)?;
                    Ok(())
                })
            },
        )
    }
}
