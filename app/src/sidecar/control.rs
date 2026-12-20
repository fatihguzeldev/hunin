//! host routing is keyed by the launch in this binding. the process handle and
//! authority to advance its generation never leave the original worker.
use super::{Result, only, state::State, text};
use crate::{
    borrowed::{self, BeginObservation},
    measurements::{Cancellation, Worker},
    probe::{ProbeInput, ProbePlan},
};
use hunin_core::{
    control::{Controller, Investigation, NewRun, RequestOutcome, RunIntent},
    knowledge::Store,
    project::Project,
};
use serde_json::{Value, json};
use std::{
    thread,
    time::{Duration, Instant},
};

mod live;
pub(super) use live::{is_live, live, recover_live};

const POLL: Duration = Duration::from_millis(15);

pub(super) fn response(outcome: &RequestOutcome) -> Value {
    let status = match outcome.state.as_str() {
        "accepted" | "dispatched" => "pending",
        "uncertain" => "uncertain",
        _ => "terminal",
    };
    json!({"status":status,"receipt":{"request_id":outcome.request.id,"run":outcome.run.id},"phase":outcome.state,"data":outcome.result})
}

fn submitted(
    controller: &Controller,
    state: &State,
    key: &str,
    intent: RunIntent,
) -> Result<Value> {
    state.put("submission", key, &json!(intent.digest()?))?;
    let accepted = controller.submit_known(key, intent)?;
    Ok(response(&accepted.outcome))
}

fn new_run(project: &Project, d: &Value) -> Result<NewRun> {
    let investigation = match d.get("investigation") {
        Some(Value::String(id)) => Investigation::Existing(project.reference(id)),
        Some(v) => serde_json::from_value(v.clone())?,
        None => Investigation::New {
            name: "Measurement".into(),
            metadata: json!({}),
        },
    };
    Ok(NewRun {
        investigation,
        label: d
            .get("label")
            .map(|_| text(d, "label").map(String::from))
            .transpose()?,
        conditions: d.get("conditions").cloned().unwrap_or(json!({})),
    })
}

pub(super) fn matches_dispatch(phase: &Value, job: &RequestOutcome) -> bool {
    phase["run"] == job.run.id && phase["generation"] == job.generation
}

// a project launch can share a key with an interrupted host reservation
// for unrelated work. only refresh the receipt for the dispatched measurement.
fn refresh_launch(project: &Project, state: &State, job: &RequestOutcome) -> Result<()> {
    let id = &job.request.id;
    if state.digest("measure", id)?.is_some()
        && state
            .get("phase", id)?
            .is_some_and(|phase| matches_dispatch(&phase, job))
        && let Some(prior) = state.receipt(id)?
        && matches!(
            prior["status"].as_str(),
            Some("accepted" | "pending" | "uncertain" | "error")
        )
    {
        let report = super::execution::report(project, job, &job.arguments["intent"])?;
        state.record(id, &report)?;
    }
    Ok(())
}

pub(super) fn control(project: &Project, a: &Value, state: &State) -> Result<Value> {
    let action = text(a, "action")?;
    let key = text(a, "request_id")?;
    let controller = Controller::new(project.clone());
    let d = a.get("details").cloned().unwrap_or(json!({}));
    if action == "replay" {
        only(a, "action project request_id details run")?;
        only(&d, "source")?;
        let source = project.source(&project.reference(text(a, "run")?), text(&d, "source")?)?;
        return Ok(crate::capture::replay(&source)?);
    }
    if action == "create_run" {
        only(a, "action project request_id details")?;
        only(&d, "label conditions investigation")?;
        return submitted(
            &controller,
            state,
            key,
            RunIntent::Create {
                run: new_run(project, &d)?,
            },
        );
    }
    only(a, "action project request_id details run launch")?;
    let run = text(a, "run")?;
    let launch = text(a, "launch")?;
    let job = controller.lookup_request(launch)?;
    // a terminal control can lose its owner independently of the capture it fenced.
    if job.run.id != run
        || !matches!(
            job.action.as_str(),
            "launch" | "attach" | "stop" | "cancel" | "finalize"
        )
    {
        return Err("effect does not belong to this run".into());
    }
    if action == "reconcile" {
        only(&d, "generation view evidence cleanup_complete")?;
        let mut answer = submitted(
            &controller,
            state,
            key,
            RunIntent::Reconcile {
                request: job.request,
                generation: d["generation"].as_i64().ok_or("generation")?,
                view: d["view"].as_u64().ok_or("view")?,
                evidence: d["evidence"].clone(),
                cleanup_complete: d["cleanup_complete"].as_bool().ok_or("cleanup_complete")?,
            },
        )?;
        if !controller
            .recorded_request(launch)
            .is_ok_and(|job| refresh_launch(project, state, &job).is_ok())
        {
            answer["limits"]["launch_receipt"] = json!("unconfirmed");
        }
        return Ok(answer);
    }
    only(&d, "")?;
    if action == "recover" {
        let mut answer = response(&job);
        if answer["status"] == "pending" {
            // The recovery snapshot is complete. Only the original request can advance.
            answer["status"] = json!("committed");
            answer["next"] = json!({
                "name":"hunin_open",
                "arguments":{"project":project.binding(),"lookup":{"request_id":launch}}
            });
        } else if refresh_launch(project, state, &job).is_err() {
            answer["limits"]["launch_receipt"] = json!("unconfirmed");
        }
        answer["view"] = json!(project.revision()?);
        answer["receipt"] = json!({"request_id":key,"run":run,"launch":launch,"action":action});
        answer["data"] = json!({"request":response(&job),"scope":controller.run_state(&job.run)?});
        return Ok(answer);
    }
    Err("unexpected control".into())
}

pub(super) fn phase(
    project: &Project,
    state: &State,
    job: &RequestOutcome,
    stage: &str,
    actions: &[&str],
) -> Result<()> {
    let launch = &job.request.id;
    let run = &job.run.id;
    state.put(
        "phase",
        launch,
        &json!({"run":run,"phase":stage,"generation":job.generation,"actions":actions}),
    )?;
    let binding = project.binding();
    let controls=actions.iter().map(|action|json!({"name":"hunin_control","arguments":{"project":binding,"action":action,"run":run,"launch":launch}})).collect::<Vec<_>>();
    state.record(launch,&json!({
        "status":"pending","receipt":{"request_id":launch,"run":run},"phase":stage,
        "control":controls.first(),"data":{"controls":controls},
        "next":{"name":"hunin_open","arguments":{"project":binding,"lookup":{"request_id":launch}}}
    }))
}

fn command(state: &State, job: &RequestOutcome, slot: &str) -> Result<Option<Value>> {
    let command = state.get(slot, &job.request.id)?;
    if command
        .as_ref()
        .is_some_and(|c| c["generation"] != job.generation || c["run"] != job.run.id)
    {
        return Err("conflict: stale owner route".into());
    }
    Ok(command)
}

fn ack(state: &State, job: &RequestOutcome, cmd: &Value, stage: &str) -> Result<()> {
    let key = text(cmd, "request_id")?;
    let reply = json!({
        "status":"committed", "phase":stage,
        "receipt":{"request_id":key,"run":job.run.id,"launch":job.request.id,"action":cmd["action"]}
    });
    state.ack_command(&job.request.id, cmd, &reply)
}

fn cancel(state: &State, worker: &Worker, store: &Store) -> Result<Option<String>> {
    let Some(cmd) = command(state, worker.launch(), "cancel")? else {
        return Ok(None);
    };
    let id = text(&cmd, "request_id")?.to_owned();
    let mut answer = match worker.cancel(store, id.clone(), Duration::from_millis(100))? {
        Cancellation::Recorded(r) => response(&r),
        Cancellation::Pending => {
            json!({"status":"pending","phase":"cancelling","receipt":{"request_id":id,"run":worker.launch().run.id}})
        }
        Cancellation::Unconfirmed => {
            json!({"status":"uncertain","phase":"unconfirmed","receipt":{"request_id":id,"run":worker.launch().run.id}})
        }
    };
    answer["receipt"]["action"] = json!("cancel");
    answer["receipt"]["launch"] = json!(worker.launch().request.id);
    state.acknowledge(&id, answer);
    Ok(Some(id))
}

fn confirm(state: &State, controller: &Controller, id: Option<String>) -> Result<()> {
    let Some(id) = id else { return Ok(()) };
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(control) = controller.lookup_request(&id)
            && !matches!(control.state.as_str(), "accepted" | "dispatched")
        {
            let mut answer = response(&control);
            answer["receipt"]["action"] = json!("cancel");
            answer["receipt"]["launch"] = control.arguments["id"].clone();
            state.acknowledge(&id, answer);
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Ok(());
        }
        thread::sleep(POLL);
    }
}

pub(super) fn method(state: &State, worker: &Worker, store: &Store) -> Result<RequestOutcome> {
    let controller = Controller::new(store.project().clone());
    let job = worker.launch();
    phase(store.project(), state, job, "running", &["cancel"])?;
    let mut pending = None;
    loop {
        let outcome = controller.lookup(&job.request)?;
        if !matches!(outcome.state.as_str(), "accepted" | "dispatched") {
            confirm(state, &controller, pending)?;
            return Ok(controller.lookup(&job.request)?);
        }
        if pending.is_none() {
            pending = cancel(state, worker, store)?;
        }
        thread::sleep(POLL);
    }
}

pub(super) fn manual_release(i: &Value) -> Result<bool> {
    match i.get("release") {
        None => Ok(false),
        Some(v) if v == "manual" => Ok(true),
        Some(v) if v == "automatic" || v == "auto" => Ok(false),
        _ => Err("invalid release policy".into()),
    }
}

pub(super) fn probe(
    project: &Project,
    a: &Value,
    state: &State,
    plan: &ProbePlan,
    input: ProbeInput,
    intent: Value,
) -> Result<RequestOutcome> {
    let manual = manual_release(&intent)?;
    let collector = plan.select(input.collector, input.function.as_deref())?;
    let function = input.function.clone();
    let peer = state.peer()?;
    let accepted = plan.submit_custom(
        project,
        project.binding(),
        text(a, "request_id")?.into(),
        input,
        intent,
    )?;
    if !accepted.newly_accepted {
        return Ok(accepted.outcome);
    }
    let controller = Controller::new(project.clone());
    let job = controller.dispatch(&accepted.outcome.request)?;
    let (job, controller) = (&job, &controller);
    drive_job(project, state, job, "preparing", move |stop| {
        let mut capture = plan.prepare_sdk(
            project,
            controller,
            job,
            Some(stop.clone()),
            collector,
            function.as_deref(),
        )?;
        // preparation and a manual release hold never consume the work budget.
        let budget = Duration::from_secs(60);
        let mut deadline;
        if manual {
            phase(
                project,
                &peer,
                job,
                "ready",
                &["release", "sample", "cancel"],
            )?;
            deadline = Instant::now() + budget;
        } else {
            capture.release()?;
            deadline = Instant::now() + budget;
            phase(
                project,
                &peer,
                job,
                "running",
                &["cancel", "sample", "finish"],
            )?;
        }
        let mut sample = Instant::now() + Duration::from_millis(50);
        let finish = loop {
            if stop.load(std::sync::atomic::Ordering::Acquire) {
                return Err("cancelled".into());
            }
            if Instant::now() >= deadline {
                return Err(if capture.is_released() {
                    "work completion deadline exceeded"
                } else {
                    "manual release deadline exceeded"
                }
                .into());
            }
            if let Some(cmd) = command(&peer, job, "command")? {
                match text(&cmd, "action")? {
                    "release" if !capture.is_released() => {
                        if Instant::now() >= deadline {
                            return Err("manual release deadline exceeded".into());
                        }
                        capture.release()?;
                        deadline = Instant::now() + budget;
                        phase(
                            project,
                            &peer,
                            job,
                            "running",
                            &["cancel", "sample", "finish"],
                        )?;
                        ack(&peer, job, &cmd, "released")?;
                    }
                    "sample" => {
                        capture.sample()?;
                        ack(&peer, job, &cmd, "sampled")?;
                    }
                    "finish" if capture.is_released() => break Some(cmd),
                    _ => return Err("invalid owner command".into()),
                }
            }
            if capture.is_released() {
                if capture.work_complete()? {
                    break None;
                }
                if Instant::now() >= sample {
                    capture.sample()?;
                    sample = Instant::now() + Duration::from_millis(50);
                }
            }
            thread::sleep(POLL);
        };
        phase(project, &peer, job, "finishing", &["cancel"])?;
        if let Some(cmd) = finish {
            ack(&peer, job, &cmd, "finishing")?;
        }
        capture.finish_for(
            deadline.saturating_duration_since(Instant::now()),
            function.as_deref(),
        )?;
        Ok(())
    })
}

pub(super) fn drive_job(
    project: &Project,
    state: &State,
    job: &RequestOutcome,
    stage: &str,
    execute: impl FnOnce(std::sync::Arc<std::sync::atomic::AtomicBool>) -> Result<()> + Send,
) -> Result<RequestOutcome> {
    let store = Store::new(project.clone());
    let controller = Controller::new(project.clone());
    phase(project, state, job, stage, &["cancel"])?;
    let mut pending = None;
    let execution = Worker::scoped(project, job, |worker, stop| {
        thread::scope(|scope| -> Result<()> {
            let owner = scope.spawn(move || execute(stop).map_err(|e| e.to_string()));
            while !owner.is_finished() {
                if pending.is_none() {
                    pending = cancel(state, worker, &store)?;
                }
                thread::sleep(POLL);
            }
            owner.join().map_err(|_| "capture owner interrupted")??;
            Ok(())
        })
    });
    confirm(state, &controller, pending)?;
    let result = controller.lookup(&job.request)?;
    if matches!(result.state.as_str(), "dispatched" | "accepted") {
        execution?;
    }
    Ok(result)
}

pub(super) fn validate_observe(intent: &Value) -> Result<borrowed::ProcessInstance> {
    observation(intent).map(|(instance, _, _)| instance)
}

fn observation(intent: &Value) -> Result<(borrowed::ProcessInstance, u64, u64)> {
    only(
        intent,
        "kind target observations schedule investigation label lifetime",
    )?;
    let schedule = &intent["schedule"];
    only(schedule, "count interval_ms")?;
    let count = schedule["count"]
        .as_u64()
        .filter(|n| (1..=1024).contains(n))
        .ok_or("observation count must be 1..1024")?;
    let interval = schedule["interval_ms"]
        .as_u64()
        .filter(|n| (10..=60000).contains(n) && (*n) * (count - 1) <= 60000)
        .ok_or("observation interval or duration limit")?;
    let p = crate::needs::proposal(&json!({"observations":intent["observations"]}))?;
    for item in p["observations"].as_array().ok_or("observations")? {
        let r = &item["requirements"];
        let valid = match item["need"].as_str() {
            Some("snapshot") => r.get("unit").is_none_or(|u| u == "bytes"),
            Some("delta") => {
                count >= 2
                    && r.get("kind").is_none_or(|k| k == "counter")
                    && r.get("unit").is_none_or(|u| u == "ns")
            }
            _ => false,
        };
        if !valid {
            return Err("borrowed process supports resident bytes and CPU counter deltas".into());
        }
    }
    let target = &intent["target"];
    only(
        target,
        "platform pid parent_pid boot_identity namespace start_identity executable name",
    )?;
    let instance: borrowed::ProcessInstance = serde_json::from_value(target.clone())?;
    if instance.pid == 0
        || instance.start_identity.trim().is_empty()
        || instance.platform.trim().is_empty()
    {
        return Err("invalid target identity".into());
    }
    Ok((instance, count, interval))
}

pub(super) fn observe(project: &Project, a: &Value, state: &State) -> Result<Value> {
    let intent = &a["intent"];
    let id = text(a, "request_id")?;
    let (instance, count, interval) = observation(intent)?;
    let mut run = new_run(project, intent)?;
    run.conditions = json!({"schedule":intent["schedule"],"observations":intent["observations"]});
    let digest = borrowed::intent(run.clone(), &instance).digest()?;
    state.put("submission", id, &json!(digest))?;
    let started = match borrowed::begin(project, project.binding(), id.into(), run, instance) {
        Ok(started) => started,
        Err(e) => {
            // a process can disappear before the first phase is visible.
            let Some(job) = Controller::new(project.clone()).matching_submission(id, &digest)?
            else {
                return Err(e.into());
            };
            return Ok(response(&job));
        }
    };
    let mut observation = match started {
        BeginObservation::Existing(outcome) => return Ok(response(&outcome)),
        BeginObservation::Started(o) => o,
    };
    let job = observation.attachment().clone();
    phase(
        project,
        state,
        &job,
        "observing",
        &["detach", "sample", "cancel"],
    )?;
    let interval = Duration::from_millis(interval);
    let mut next = Instant::now() + interval;
    let mut remaining = count - 1;
    let mut control = None;
    while remaining > 0 {
        if let Some(cmd) = command(state, &job, "command")? {
            if cmd["action"] == "sample" {
                if let Err(error) = observation.snapshot() {
                    let outcome = Controller::new(project.clone()).recorded_request(id)?;
                    if outcome.state != "failed" {
                        return Err(error.into());
                    }
                    let key = text(&cmd, "request_id")?;
                    let mut answer = response(&outcome);
                    let mut sample = answer.clone();
                    sample["receipt"] =
                        json!({"request_id":key,"run":job.run.id,"launch":id,"action":"sample"});
                    if state.ack_command(id, &cmd, &sample).is_err() {
                        answer["limits"]["control_receipt"] = json!("unconfirmed");
                    }
                    return Ok(answer);
                }
                ack(state, &job, &cmd, "sampled")?;
            } else {
                control = Some(cmd);
                break;
            }
        }
        if Instant::now() >= next {
            observation.snapshot()?;
            remaining -= 1;
            next += interval;
        } else {
            thread::sleep(POLL.min(next.saturating_duration_since(Instant::now())));
        }
    }
    let key = match &control {
        Some(c) => text(c, "request_id")?.to_owned(),
        None => Project::new_id()?,
    };
    let stopped = if control.as_ref().is_some_and(|c| c["action"] == "cancel") {
        observation.cancel(key.clone())?
    } else {
        observation.stop(key.clone())?
    };
    let mut answer = response(&stopped);
    if let Some(cmd) = control {
        let mut ack = answer.clone();
        ack["receipt"]["launch"] = json!(id);
        ack["receipt"]["action"] = cmd["action"].clone();
        if state.ack_command(id, &cmd, &ack).is_err() {
            answer["limits"]["control_receipt"] = json!("unconfirmed");
        }
    }
    answer["receipt"] = json!({"request_id":id,"run":job.run.id,"detach":key});
    Ok(answer)
}

#[cfg(test)]
mod tests;
