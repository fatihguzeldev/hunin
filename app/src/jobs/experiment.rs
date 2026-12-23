use super::*;

// A coordinator may disappear between the durable admission decision and the
// first confirmed result. Never turn that slot back into unstarted work.
pub(super) fn settle_positions(item: &mut Value) {
    let stopped = item["status"] == "stopped";
    if let Some(slots) = item.get_mut("positions").and_then(Value::as_array_mut) {
        for slot in slots
            .iter_mut()
            .filter(|s| matches!(s["status"].as_str(), Some("active" | "preparing")))
        {
            slot["status"] = json!(if stopped { "stopped" } else { "uncertain" });
        }
    }
}

impl Worker<'_> {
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

    pub(super) fn experiment(&self, schedule: &Value) -> Result<Value> {
        let trials = schedule["trials"].as_array().context("expected trials")?;
        let mut history = vec![];
        for (position, trial) in trials.iter().enumerate() {
            if let Err(error) = hunin_experiments::admit(schedule, &history) {
                return Ok(
                    json!({"status":"partial","history":history,"reason":error.to_string(),"next":position}),
                );
            }
            let warmups = trial["warmups"].as_u64().unwrap_or_default();
            let phases = trial["preparation"]["phases"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|p| {
                    (0..p["max_attempts"].as_u64().unwrap())
                        .map(move |i| (p["phase"].as_str().unwrap(), p, i))
                });
            let measured =
                (0..=warmups).map(|i| (if i == warmups { "measure" } else { "warmup" }, trial, i));
            let mut ready = false;
            let mut deadline = None;
            for (step, (role, stage, attempt)) in phases.chain(measured).enumerate() {
                if role == "ready" && ready {
                    continue;
                }
                let recording = id();
                let plan = &stage["plan"];
                let reviewed = &stage["preview"];
                let preparing = matches!(role, "reset" | "ready");
                let measuring = role == "measure";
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
                    if preparing && deadline.is_none() {
                        deadline = Some(
                            Instant::now()
                                + Duration::from_millis(
                                    trial["preparation"]["timeout_ms"].as_u64().unwrap(),
                                ),
                        );
                    }
                    if preparing && deadline.is_some_and(|d| Instant::now() >= d) {
                        return Ok(
                            json!({"status":"partial","history":history,"next":position+1,"reason":"preparation timed out"}),
                        );
                    }
                    if !preview(plan).is_ok_and(|current| current == *reviewed)
                        || (preparing
                            && !preview(&trial["plan"])
                                .is_ok_and(|current| current == trial["preview"]))
                    {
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
                        let slot=&mut experiment["positions"][position];
                        slot["status"]=json!(if measuring{"active"}else{"preparing"});
                        slot["recordings"].as_array_mut().context("invalid attempt")?.push(json!(recording));
                        let trial_id=slot["id"].clone();
                        experiment["links"].as_array_mut().context("missing schedule links")?.push(json!(recording));
                        c.put(json!({"id":recording,"kind":"recording","origin":"trial","work":{"state":"preparing"},"plan":public(plan),"preview":public(reviewed),"trial":position,"step":step,"trial_id":trial_id,"phase":role,"phase_attempt":attempt,"warmup":role=="warmup","case":trial["case"],"experiment":self.owner,"status":"active"}))?;
                        c.put(experiment)?;
                        if step==0 {c.reserve_position(self.owner,self.secret,position)?;}
                        Ok(true)
                    })?;
                    if admitted {
                        break;
                    }
                }
                let mut summary = self
                    .record(
                        &recording,
                        plan,
                        reviewed,
                        if preparing { deadline } else { None },
                        if !preparing {
                            trial.get("external")
                        } else {
                            None
                        },
                    )
                    .unwrap_or_else(|e| json!({"status":"uncertain","error":e.to_string()}));
                if !preparing && trial.get("external").is_some() {
                    self.close_external(&recording, &mut summary)?;
                }
                let expired = preparing && deadline.is_some_and(|d| Instant::now() >= d);
                if expired {
                    summary["status"] = json!("partial");
                    summary["preparation_timeout"] = json!(true);
                }
                let complete = summary["status"] == "complete";
                let retry = role == "ready"
                    && !complete
                    && !expired
                    && attempt + 1 < stage["max_attempts"].as_u64().unwrap()
                    && summary["execution"]["stop_reason"] == "exit"
                    && summary["execution"]["exit_code"] == 0
                    && summary["execution"]["stdout_truncated"] != true
                    && summary["execution"]["stderr_truncated"] != true
                    && summary["checks"]
                        .as_array()
                        .is_some_and(|checks| checks.iter().any(|c| c["passed"] == false))
                    && summary["sources"]
                        .as_array()
                        .is_some_and(|ss| ss.iter().all(|s| s["status"] == "complete"));
                if role == "ready" && complete {
                    ready = true;
                }
                if measuring || (!complete && !retry) {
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
                    actual["preparation"] = json!(if measuring && actual["released"] == true {
                        "passed"
                    } else {
                        "failed"
                    });
                    actual["phase"] = json!(role);
                    actual["checks"] = summary["checks"].clone();
                    actual["recording"] = json!(recording);
                    let comparison = &schedule["comparison"];
                    if measuring
                        && comparison["measurement"]["source"] == "sdk"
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
                    recovery::close(&mut item, summary.clone());
                    c.put(item)?;
                    let mut exp = c.get(self.owner)?;
                    exp["history"] = json!(history);
                    if exp["external"]["recording"] == recording {
                        exp["external"] = summary["execution"]["external"].clone();
                    }
                    if measuring || (!complete && !retry) {
                        exp["positions"][position]["status"] =
                            json!(if summary["status"] == "uncertain" {
                                "uncertain"
                            } else if summary["status"] == "stopped" {
                                "stopped"
                            } else if !measuring {
                                "preparation_failed"
                            } else if history.last().is_some_and(|v| v["passed"] == true) {
                                "completed"
                            } else {
                                "failed"
                            });
                    }
                    c.put(exp)?;
                    Ok(())
                })?;
                if retry {
                    continue;
                }
                if expired {
                    return Ok(
                        json!({"status":"partial","history":history,"reason":"preparation timed out","next":position+1,"recording":recording}),
                    );
                }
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
                if summary["execution"]["stop_reason"] != "exit"
                    && summary["execution"]["stop_reason"] != "external completion"
                {
                    return Ok(
                        json!({"status":if summary["status"]=="stopped"{"stopped"}else{"uncertain"},"history":history,"next":position+1,"reason":"trial did not reach a confirmed exit","recording":recording}),
                    );
                }
                if (!complete && !measuring)
                    || matches!(summary["status"].as_str(), Some("stopped" | "uncertain"))
                {
                    return Ok(
                        json!({"status":summary["status"],"history":history,"next":position+1,"reason":"trial interrupted or preparation failed"}),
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
