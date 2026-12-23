//! A submitted request owns at most one worker. The request receipt never
//! contains the private dispatch grant or raw environment supplied to a run.
use super::*;
use crate::rolling::Buffer;
use hunin_project::{Change, id};
use std::{
    cell::RefCell,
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
    }
    Ok(schedule)
}

fn lock(dir: &Path, owner: &str) -> Result<File> {
    ensure!(
        owner.len() == 36 && owner.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '-'),
        "invalid worker identity"
    );
    let path = dir.join(format!("{owner}.lock"));
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    file.try_lock().context("worker is still active")?;
    Ok(file)
}

pub fn recover(dir: &Path, c: &Change, owner: &str) -> Result<Value> {
    let mut item = c.get(owner)?;
    ensure!(
        workspace::active(&item["status"])
            && matches!(item["kind"].as_str(), Some("experiment" | "recording"))
            && item["origin"] == "local",
        "not an unsettled local operation"
    );
    let _guard = lock(dir, owner)?;
    let claimed = c.worker_claimed(owner)?;
    c.release(owner)?;
    let status = if claimed { "uncertain" } else { "unstarted" };
    item["status"] = json!(status);
    item["recovery"] = json!({"execution":if claimed{"unconfirmed"}else{"not dispatched"},"retry":false,"coverage":"unknown"});
    if let Some(links) = item["links"].as_array() {
        for link in links {
            let mut record = c.get(link.as_str().context("missing trial")?)?;
            if record["status"] == "active" {
                record["status"] = json!("uncertain");
                c.put(record)?;
            }
        }
    }
    c.put(item)?;
    Ok(json!({"id":owner,"status":status}))
}

// Only the original live coordinator can consume this request. A restored
// database, a new client, or a new worker cannot redispatch a position.
pub fn resume(c: &Change, args: &Value) -> Result<Value> {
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
            ensure!(expect==&visible,"reviewed inputs or selected project changed");
        }
        let kind=if experiment{"experiment"}else{"recording"};
        c.reserve(&owner,&secret)?;
        let mut item = json!({"id":owner,"kind":kind,"origin":"local","plan":public(&args["plan"]),"method":public(&method),"request":args["request"],"preview":visible,"status":"accepted","links":[]});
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
    let guard = lock(dir, owner)?;
    db.change(|c| {
        c.claim(owner, secret)?;
        let mut item = c.get(owner)?;
        item["status"] = json!("active");
        c.put(item)?;
        Ok(())
    })?;
    let worker = Worker {
        db: RefCell::new(db),
        owner,
        secret,
    };
    let result = if input["experiment"] == true {
        worker.experiment(&input["review"])
    } else {
        worker.record(owner, &input["plan"], &input["review"])
    };
    let outcome = result.unwrap_or_else(
        |error| json!({"status":"uncertain","error":format!("{error:#}"),"coverage":"unknown"}),
    );
    worker.db.borrow_mut().finalize(|c| {
        c.authorized(owner, secret)?;
        let mut item = c.get(owner)?;
        item["status"] = outcome["status"].clone();
        item["summary"] = outcome;
        c.put(item)?;
        c.release(owner)
    })?;
    drop(guard);
    let _ = std::fs::remove_file(dir.join(format!("{owner}.lock")));
    hunin_capture::drain_cleanup();
    Ok(())
}

struct Worker<'a> {
    db: RefCell<Project>,
    owner: &'a str,
    secret: &'a str,
}

impl Worker<'_> {
    fn publish(&self, recording: &str, source: &str, row: Value) -> Result<()> {
        let decoded = self.db.borrow_mut().change(|c| {
            c.authorized(self.owner, self.secret)?;
            if let Some(original) = row.get("artifact") {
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
            c.publish(
                recording,
                source,
                generation,
                &id(),
                std::slice::from_ref(&row),
                None,
            )?;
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

    fn control(&self, buffer: Option<&Buffer>, recording: Option<&str>) -> Result<Option<String>> {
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
                let saved = db.change(|c| {
                    c.authorized(self.owner, self.secret)?;
                    let outcome = buffer
                        .context("no rolling session")?
                        .save(c, self.owner, &cmd)?;
                    c.settle(self.owner, cmd.clone(), outcome)
                });
                if let Err(error) = saved {
                    db.finalize(|c| {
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

    fn record(&self, recording: &str, plan: &Value, review: &Value) -> Result<Value> {
        let buffer = RefCell::new(plan.get("rolling").map(Buffer::new).transpose()?);
        if let Some(b) = buffer.borrow_mut().as_mut() {
            b.configure(review);
            self.db
                .borrow()
                .update_monitor(self.owner, self.secret, &b.monitor())?;
        }
        hunin_capture::record(
            plan,
            review,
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
                    self.db
                        .borrow()
                        .update_monitor(self.owner, self.secret, &b.monitor())
                } else {
                    self.publish(recording, source, row)
                }
            },
            &mut || self.control(buffer.borrow().as_ref(), Some(recording)),
        )
    }

    fn await_admission(&self, position: usize) -> Result<bool> {
        let start = Instant::now();
        loop {
            if self.control(None, None)?.is_some() {
                return Ok(false);
            }
            let state = self.db.borrow().read(None, |v| {
                v.authorized(self.owner, self.secret)?;
                v.get(self.owner)
            })?;
            match state["admission"].as_str() {
                Some("stop_admission") => return Ok(false),
                Some("pause" | "resume") => {
                    let timeout = Duration::from_millis(
                        state["pause_timeout_ms"]
                            .as_u64()
                            .context("missing pause deadline")?,
                    );
                    if start.elapsed() >= timeout {
                        return Ok(false);
                    }
                    if state["status"] != "paused" || state["admission"] == "resume" {
                        self.db.borrow_mut().finalize(|c| {
                            c.authorized(self.owner, self.secret)?;
                            let mut item = c.get(self.owner)?;
                            if item["version"] == state["version"] {
                                item["next"] = json!(position);
                                if item["admission"] == "resume" {
                                    item["admission"] = Value::Null;
                                    item["status"] = json!("active");
                                } else {
                                    item["status"] = json!("paused");
                                }
                                c.put(item)?;
                            }
                            Ok(())
                        })?;
                    } else {
                        thread::sleep(Duration::from_millis(30));
                    }
                }
                None => return Ok(true),
                _ => bail!("unrecognized admission state"),
            }
        }
    }

    fn experiment(&self, schedule: &Value) -> Result<Value> {
        let trials = schedule["trials"].as_array().context("expected trials")?;
        let mut history = vec![];
        for (position, trial) in trials.iter().enumerate() {
            if let Err(error) = hunin_experiments::admit(schedule, &history) {
                return Ok(
                    json!({"status":"partial","history":history,"reason":error.to_string(),"next":position}),
                );
            }
            let warmups = trial["warmups"].as_u64().unwrap_or_default();
            for step in 0..=warmups {
                let recording = id();
                let plan = &trial["plan"];
                let reviewed = &trial["preview"];
                loop {
                    if self.control(None, None)?.is_some() {
                        return Ok(
                            json!({"status":"stopped","history":history,"next":position,"step":step}),
                        );
                    }
                    if step == 0 && !self.await_admission(position)? {
                        return Ok(
                            json!({"status":"stopped","history":history,"next":position,"unstarted_step":true,"reason":"admission stopped or pause expired"}),
                        );
                    }
                    if !preview(plan).is_ok_and(|current| current == *reviewed) {
                        return Ok(
                            json!({"status":"partial","history":history,"next":position,"step":step,"attempted":position+usize::from(step>0),"reason":"binding changed before dispatch","unstarted_step":true}),
                        );
                    }
                    // Reserve the slot and its first effect in the same write
                    // that checks for a racing pause or stop.
                    let admitted=self.db.borrow_mut().change(|c|{
                        c.authorized(self.owner,self.secret)?;
                        let mut experiment=c.get(self.owner)?;
                        if c.control(self.owner)?.is_some() || (step==0 && !experiment["admission"].is_null()) {return Ok(false)}
                        experiment["next"]=json!(position+1);
                        experiment["links"].as_array_mut().context("missing schedule links")?.push(json!(recording));
                        c.put(json!({"id":recording,"kind":"recording","origin":"trial","plan":public(plan),"preview":public(reviewed),"trial":position,"step":step,"warmup":step<warmups,"case":trial["case"],"experiment":self.owner,"status":"active"}))?;
                        c.put(experiment)?;
                        Ok(true)
                    })?;
                    if admitted {
                        break;
                    }
                }
                let summary = self
                    .record(&recording, plan, reviewed)
                    .unwrap_or_else(|e| json!({"status":"uncertain","error":e.to_string()}));
                let complete = summary["status"] == "complete";
                if step == warmups || !complete {
                    let mut actual = summary["execution"].clone();
                    if !actual.is_object() {
                        actual = json!({});
                    }
                    actual["exit"] = actual["exit_code"].clone();
                    actual["status"] = if complete {
                        json!("completed")
                    } else {
                        summary["status"].clone()
                    };
                    actual["sources"] = summary["sources"].clone();
                    actual["measurement"] = json!(if summary["sources"].as_array().is_some_and(
                        |sources| sources
                            .iter()
                            .all(|s| s["required"] == false || s["status"] == "complete")
                    ) {
                        "complete"
                    } else {
                        "partial"
                    });
                    actual["preparation"] =
                        json!(if step == warmups && actual["released"] == true {
                            "passed"
                        } else {
                            "failed"
                        });
                    actual["checks"] = summary["checks"].clone();
                    actual["recording"] = json!(recording);
                    let comparison = &schedule["comparison"];
                    if comparison["measurement"]["source"] == "sdk"
                        && (trial["case"] == comparison["a"] || trial["case"] == comparison["b"])
                    {
                        let rows = self
                            .db
                            .borrow()
                            .read(None, |v| v.rows(&recording, Some("sdk")))?;
                        hunin_experiments::workload::observe(
                            &comparison["method"],
                            &rows,
                            &mut actual,
                        );
                    }
                    history.push(hunin_experiments::outcome(schedule, position, &actual)?);
                }
                self.db.borrow_mut().finalize(|c| {
                    c.authorized(self.owner, self.secret)?;
                    let mut item = c.get(&recording)?;
                    item["status"] = summary["status"].clone();
                    item["summary"] = summary.clone();
                    c.put(item)?;
                    let mut exp = c.get(self.owner)?;
                    exp["history"] = json!(history);
                    c.put(exp)?;
                    Ok(())
                })?;
                // A failed output check cannot turn an operator's stop into
                // an eligible "continue_on: failed" outcome.
                if summary["execution"]["stop_reason"] == "stop" {
                    return Ok(
                        json!({"status":"stopped","history":history,"next":position+1,"reason":"observation stopped","stopped_recording":recording}),
                    );
                }
                if summary["execution"]["stop_reason"] == "terminate" {
                    return Ok(
                        json!({"status":if summary["execution"]["exited"]==true || summary["execution"]["started"]==false{"stopped"}else{"uncertain"},"history":history,"next":position+1,"reason":"owned trial cancelled","cancelled_recording":recording}),
                    );
                }
                if summary["execution"]["stop_reason"] != "exit" {
                    return Ok(
                        json!({"status":if summary["status"]=="stopped"{"stopped"}else{"uncertain"},"history":history,"next":position+1,"reason":"trial did not reach a confirmed exit","recording":recording}),
                    );
                }
                if (!complete && step < warmups)
                    || matches!(summary["status"].as_str(), Some("stopped" | "uncertain"))
                {
                    return Ok(
                        json!({"status":summary["status"],"history":history,"next":position,"reason":"trial interrupted or preparation failed"}),
                    );
                }
            }
        }
        let passed = history.iter().all(|h| h["passed"] == true);
        Ok(
            json!({"status":if passed{"complete"}else{"failed"},"schedule_complete":true,"history":history,"attempted":trials.len()}),
        )
    }
}
