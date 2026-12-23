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
        let buffer = Buffer::new(spec)?;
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
        ensure!(
            trial["replays"] == 0,
            "device replay requires a bounded replay provider"
        );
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
    c.release(owner)?;
    item["status"] = json!("uncertain");
    item["recovery"] = json!({"execution":"unconfirmed","retry":false,"coverage":"unknown"});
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
    Ok(json!({"id":owner,"status":"uncertain"}))
}

pub fn submit(db: &mut Project, dir: &Path, op: &str, args: &Value) -> Result<Value> {
    let owner = id();
    let secret = id();
    let mut payload = Value::Null;
    let (receipt,fresh)=db.submit(op,args,|c|{
        let experiment=op=="experiment";
        let reviewed=if experiment{schedule(&args["method"])?}else{
            let review=preview(&args["plan"])?;
            ensure!(review["admissible"]==true,"required source unavailable, inspect preview");
            review
        };
        let mut visible=public(&reviewed);
        visible["project"]=json!(c.project);
        if let Some(expect)=args.get("preview"){
            ensure!(expect==&visible,"reviewed inputs or selected project changed");
        }
        let kind=if experiment{"experiment"}else{"recording"};
        c.reserve(&owner,&secret)?;
        c.put(json!({"id":owner,"kind":kind,"origin":"local","plan":public(&args["plan"]),"method":public(&args["method"]),"request":args["request"],"preview":visible,"status":"accepted","links":[]}))?;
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
                let info =
                    workspace::artifact(c, recording, source, text(original, "format")?, &bytes)?;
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

    fn control(&self, buffer: Option<&Buffer>) -> Result<Option<String>> {
        let mut db = self.db.borrow_mut();
        let Some(cmd) = db.read(None, |v| {
            v.authorized(self.owner, self.secret)?;
            v.control(self.owner)
        })?
        else {
            return Ok(None);
        };
        let action = text(&cmd, "action")?.to_owned();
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
            return Ok(None);
        }
        db.finalize(|c| {
            c.authorized(self.owner, self.secret)?;
            c.settle(
                self.owner,
                cmd,
                json!({"status":"delivered","action":action}),
            )
        })?;
        Ok(Some(action))
    }

    fn record(&self, recording: &str, plan: &Value, review: &Value) -> Result<Value> {
        let buffer = RefCell::new(plan.get("rolling").map(Buffer::new).transpose()?);
        hunin_capture::record(
            plan,
            review,
            &mut |source, row| {
                if source == "@control" {
                    return self.db.borrow_mut().finalize(|c| {
                        c.authorized(self.owner, self.secret)?;
                        let pending = c.control(self.owner)?.context("no pending control")?;
                        for key in ["id", "action", "source"] {
                            ensure!(pending[key] == row[key], "unexpected control response");
                        }
                        c.settle(self.owner, pending, row)
                    });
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
            &mut || self.control(buffer.borrow().as_ref()),
        )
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
                if self.control(None)?.is_some() {
                    return Ok(json!({"status":"stopped","history":history,"next":position}));
                }
                let recording = id();
                let plan = &trial["plan"];
                let reviewed = &trial["preview"];
                if !preview(plan).is_ok_and(|current| current == *reviewed) {
                    return Ok(
                        json!({"status":"partial","history":history,"next":position,"step":step,"attempted":position+usize::from(step>0),"reason":"binding changed before dispatch","unstarted_step":true}),
                    );
                }
                self.db.borrow_mut().change(|c|{
                    c.authorized(self.owner,self.secret)?;
                    let mut experiment=c.get(self.owner)?;
                    experiment["links"].as_array_mut().context("missing schedule links")?.push(json!(recording));
                    c.put(json!({"id":recording,"kind":"recording","origin":"trial","plan":public(plan),"preview":public(reviewed),"trial":position,"step":step,"warmup":step<warmups,"case":trial["case"],"experiment":self.owner,"status":"active"}))?;
                    c.put(experiment)?;
                    Ok(())
                })?;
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
