//! the caller routes a signal. only the owner may accept it in the project.
use super::{
    Controller, Duration, Instant, POLL, Project, Result, State, Value, json, only, response, text,
    thread,
};
use crate::sidecar::{error, reply::contended, state::request_digest, tools::MAX_WAIT_MS};
use hunin_core::project::{Error, ProjectBinding};
use std::path::Path;

pub(in crate::sidecar) fn is_live(action: &str) -> bool {
    matches!(
        action,
        "release" | "sample" | "finish" | "detach" | "cancel" | "stop_admission"
    )
}

fn unconfirmed(a: &Value) -> Value {
    let mut receipt = json!({"request_id":a["request_id"],"action":a["action"]});
    for k in ["run", "launch", "coordination"] {
        if let Some(v) = a.get(k) {
            receipt[k] = v.clone();
        }
    }
    json!({"status":"uncertain","phase":"unconfirmed","receipt":receipt})
}

pub(in crate::sidecar) fn live(
    root: &Path,
    binding: &ProjectBinding,
    a: &Value,
    received: Instant,
) -> Result<Value> {
    let ms = a["wait_ms"]
        .as_u64()
        .unwrap_or(MAX_WAIT_MS)
        .min(MAX_WAIT_MS);
    let deadline = received + Duration::from_millis(ms);
    let id = text(a, "request_id")?;
    let admit = || -> Result<(State, Value)> {
        let project = Project::try_open_read_only(root, binding)?;
        let controller = Controller::new(project);
        let state = State::try_writer(root, binding)?;
        // committed keys are immutable. replay does not need the host write lock.
        if let Some(digest) = state.digest("control", id)? {
            if digest != request_digest("control", a)? {
                return Err("conflict: request key already reserved".into());
            }
            let prior = state.receipt(id)?.ok_or("missing control receipt")?;
            return Ok((state, prior));
        }
        let answer = state.reserve_with("control", a, |state| {
            if ms != 0 && Instant::now() >= deadline {
                return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into());
            }
            let mut answer = match enqueue(&controller, state, a) {
                Ok(v) => v,
                Err(e) if contended(&*e) => return Err(e),
                Err(e) => error(e),
            };
            answer["receipt"]["request_id"] = json!(id);
            answer["receipt"]["action"] = a["action"].clone();
            Ok(Some(answer))
        })?;
        Ok((state, answer.ok_or("missing control receipt")?))
    };
    // no sqlite call starts a fresh timeout. zero permits a single nonblocking attempt.
    let state = loop {
        match admit() {
            Ok((_, answer)) if answer["status"] == "pending" || answer["phase"] == "uncertain" => {
                return recover_live(root, binding, &answer);
            }
            Ok((_, answer)) if answer["phase"] != "unconfirmed" => return Ok(answer),
            Ok((state, answer)) => {
                let observed = recover_live(root, binding, &answer)?;
                if matches!(observed["status"].as_str(), Some("terminal" | "error"))
                    || Instant::now() >= deadline
                {
                    return Ok(observed);
                }
                break state;
            }
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut) =>
            {
                return Ok(unconfirmed(a));
            }
            Err(e) if contended(&*e) => (),
            Err(e) => return Err(e),
        }
        thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        if Instant::now() >= deadline {
            return Ok(unconfirmed(a));
        }
    };
    while Instant::now() < deadline {
        thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        match state.receipt(id) {
            Ok(Some(answer)) if answer["phase"] != "unconfirmed" => return Ok(answer),
            Ok(_) => (),
            Err(e) if contended(&*e) => (),
            Err(e) => return Err(e),
        }
    }
    recover_live(root, binding, &unconfirmed(a))
}

// read completion before the control. a terminal generation cannot accept a
// new cancellation after this point. a queued message alone proves nothing.
pub(in crate::sidecar) fn recover_live(
    root: &Path,
    binding: &ProjectBinding,
    reply: &Value,
) -> Result<Value> {
    let a = &reply["receipt"];
    let action = match a["action"].as_str() {
        Some("cancel") => "cancel",
        Some("detach") => "stop",
        _ => return Ok(reply.clone()),
    };
    let inspect = || -> Result<Value> {
        let controller = Controller::new(Project::try_open_read_only(root, binding)?);
        let launch = controller.recorded_request(text(a, "launch")?)?;
        if launch.run.id != text(a, "run")? {
            return Err("conflict: control run mismatch".into());
        }
        match controller.recorded_request(text(a, "request_id")?) {
            Ok(control)
                if control.action == action
                    && control.run == launch.run
                    && control.arguments == json!(launch.request) =>
            {
                let mut result = response(&control);
                result["receipt"] = a.clone();
                Ok(result)
            }
            Ok(_) => Err("conflict: control intent mismatch".into()),
            Err(Error::NotFound(_))
                if !matches!(
                    launch.state.as_str(),
                    "accepted" | "dispatched" | "uncertain"
                ) =>
            {
                let mut conflict =
                    crate::sidecar::tool_error("conflict", "launch already finished");
                conflict["receipt"] = a.clone();
                conflict["data"]["request"] = response(&launch);
                Ok(conflict)
            }
            Err(Error::NotFound(_)) => Ok(reply.clone()),
            Err(e) => Err(e.into()),
        }
    };
    match inspect() {
        Err(e) if contended(&*e) => Ok(reply.clone()),
        answer => answer,
    }
}

fn enqueue(controller: &Controller, state: &State, a: &Value) -> Result<Value> {
    let action = text(a, "action")?;
    if let Some(details) = a.get("details") {
        only(details, "")?;
    }
    if action == "stop_admission" {
        only(a, "action project request_id details coordination wait_ms")?;
        let id = text(a, "coordination")?;
        state.get("group", id)?.ok_or("group not found")?;
        state.put("stop", id, &json!(true))?;
        return Ok(json!({"status":"committed","receipt":{"coordination":id}}));
    }
    only(a, "action project request_id details run launch wait_ms")?;
    let run = text(a, "run")?;
    let launch = text(a, "launch")?;
    if action == "cancel"
        && let Some(prior) = state.receipt(launch)?
        && prior["receipt"]["kind"] == "profile"
    {
        if !matches!(prior["status"].as_str(), Some("accepted" | "pending"))
            || prior["cancel_requested"] == true
        {
            return Err("conflict: profile request is not active".into());
        }
        state.cancel_profile(launch, run)?;
        return Ok(
            json!({"status":"committed","receipt":{"run":run,"launch":launch},"phase":"cancel_requested"}),
        );
    }
    let job = controller.recorded_request(launch)?;
    if job.run.id != run || !matches!(job.action.as_str(), "launch" | "attach") {
        return Err("launch does not belong to this run".into());
    }
    if job.state == "uncertain" {
        return Ok(unconfirmed(a));
    }
    if job.state != "dispatched" {
        let mut conflict =
            crate::sidecar::tool_error("conflict", &format!("launch is {}", job.state));
        conflict["data"]["request"] = response(&job);
        return Ok(conflict);
    }
    let Some(phase) = state.get("phase", launch)? else {
        return Ok(unconfirmed(a));
    };
    if phase["run"] != run
        || phase["generation"] != job.generation
        || !phase["actions"]
            .as_array()
            .is_some_and(|l| l.iter().any(|v| v == action))
    {
        return Err("conflict: action not available in this phase".into());
    }
    let slot = if action == "cancel" && job.action == "launch" {
        "cancel"
    } else {
        "command"
    };
    let signal =
        json!({"action":action,"request_id":a["request_id"],"run":run,"generation":job.generation});
    if !state.try_put(slot, launch, &signal)? {
        return Err("conflict: another control is in flight".into());
    }
    Ok(unconfirmed(a))
}
