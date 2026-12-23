use crate::{
    bindings::checks::Outputs,
    cleanup::{self, Cleanup, Lifecycle},
    output::Output,
    platforms::{self, Instance},
    preview,
    sources::provider,
    stream::{Emit, EmitBatch, Source, original},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::Path,
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

fn ns(start: Instant) -> u64 {
    start.elapsed().as_nanos() as u64
}
fn launch_command(
    plan: &Value,
    actual: &Value,
    dir: &Path,
    sources: &[Source],
    page: Option<&crate::sources::Page>,
) -> Result<Command> {
    let mut cmd = Command::new(
        actual["binding"]["launch_path"]
            .as_str()
            .context("invalid executable")?,
    );
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.arg0(plan["argv"][0].as_str().unwrap());
    }
    cmd.current_dir(actual["binding"]["cwd"].as_str().unwrap());
    // Only this invocation may grant an observation or release channel.
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("HUNIN_")
        {
            cmd.env_remove(name);
        }
    }
    if let Some(vars) = plan["env"].as_object() {
        for (k, v) in vars {
            cmd.env(k, v.as_str().unwrap());
        }
    }
    let mut args: Vec<String> = plan["argv"]
        .as_array()
        .unwrap()
        .iter()
        .skip(1)
        .map(|s| s.as_str().unwrap().to_owned())
        .collect();
    if let Some(page) = page {
        *args.last_mut().context("missing page argument")? = page.url()?;
    }
    for source in sources.iter().filter(|s| s.enabled) {
        let p = provider(&source.id).context("source disappeared")?;
        p.prepare(&mut cmd, dir, &mut args, plan, &actual["binding"])?;
        if p.hold {
            if source.optional() {
                cmd.env("HUNIN_OPTIONAL", &source.id);
            }
            cmd.env("HUNIN_READY", dir.join("ready"))
                .env("HUNIN_GO", dir.join("go"));
        }
    }
    if let Some(input) = plan["stdin"].as_str() {
        fs::write(dir.join("stdin"), input)?;
        cmd.stdin(File::open(dir.join("stdin"))?);
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    Ok(cmd)
}

fn checks(plan: &Value, execution: &Value, sdk: &Outputs, sources: &[Value]) -> Vec<Value> {
    let mut result = vec![];
    let clean = execution["exited"] == true
        && sources
            .iter()
            .any(|s| s["id"] == "sdk" && s["status"] == "complete");
    if let Some(criteria) = plan["checks"].as_object() {
        for (name, expected) in criteria {
            if name == "sdk" {
                for key in expected.as_object().unwrap().keys() {
                    result.push(sdk.verdict(key, clean));
                }
            } else {
                let valid =
                    execution["exited"] == true && execution[format!("{name}_truncated")] != true;
                let passed = valid && execution[name] == *expected;
                result.push(json!({"name":name,"expected":expected,"actual":execution[name],"passed":passed,
                    "verdict":if !valid {"unavailable"}else if passed {"passed"}else{"failed"},
                    "rule":"process.output.equal/1","source":"execution","target":execution["target"]}));
            }
        }
    }
    result
}

// Reap only a launch we own. A missing PID can be a normal exit between
// try_wait and the OS counter read. Access and identity errors remain losses.
fn exit_during_read(
    error: &anyhow::Error,
    child: Option<&mut std::process::Child>,
) -> Result<Option<ExitStatus>> {
    let Some(child) = child else { return Ok(None) };
    let gone = error
        .downcast_ref::<std::io::Error>()
        .and_then(|e| e.raw_os_error())
        .is_some_and(|code| matches!(code, libc::ESRCH | libc::ENOENT));
    if !gone {
        return Ok(None);
    }
    // Kernel teardown can precede waitable status, especially for large processes.
    let until = Instant::now() + Duration::from_millis(40);
    while Instant::now() < until {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        thread::sleep(Duration::from_millis(1));
    }
    child.try_wait().map_err(Into::into)
}
fn signal(_status: Option<ExitStatus>) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        _status.and_then(|s| s.signal())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn terminate_owned(child: &mut std::process::Child, _binding: &Value) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    if _binding.get("safari").is_some() {
        // Let the coordinator DELETE only its own automation session. This
        // unreaped PID cannot be reused, including between this check and kill.
        return if unsafe { libc::kill(child.id() as i32, libc::SIGTERM) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        };
    }
    child.kill()
}

fn stop_owned(
    child: &mut std::process::Child,
    binding: &Value,
) -> Result<(Option<ExitStatus>, Option<String>)> {
    // Keep closure bounded if the coordinator is still cleaning up a session.
    let error = terminate_owned(child, binding).err().map(|e| e.to_string());
    let since = Instant::now();
    while since.elapsed() < Duration::from_secs(1) {
        if let Some(end) = child.try_wait()? {
            return Ok((Some(end), error));
        }
        thread::sleep(Duration::from_millis(2));
    }
    Ok((
        None,
        Some(error.unwrap_or_else(|| "owned exit unconfirmed".into())),
    ))
}

pub fn record(
    plan: &Value,
    reviewed: &Value,
    emit: &mut Emit,
    control: &mut dyn FnMut() -> Result<Option<String>>,
) -> Result<Value> {
    record_with_lifecycle(plan, reviewed, emit, control, &mut |event| {
        if let Lifecycle::Pending(cleanup) = event {
            CLEANUP.lock().unwrap().push(thread::spawn(move || {
                cleanup.wait();
            }));
        }
        Ok(())
    })
}

pub fn record_with_lifecycle(
    plan: &Value,
    reviewed: &Value,
    emit: &mut Emit,
    control: &mut dyn FnMut() -> Result<Option<String>>,
    lifecycle: &mut dyn FnMut(Lifecycle) -> Result<()>,
) -> Result<Value> {
    record_with_deadline(plan, reviewed, None, emit, control, lifecycle)
}

pub fn record_with_deadline(
    plan: &Value,
    reviewed: &Value,
    outer: Option<Instant>,
    emit: &mut Emit,
    control: &mut dyn FnMut() -> Result<Option<String>>,
    lifecycle: &mut dyn FnMut(Lifecycle) -> Result<()>,
) -> Result<Value> {
    record_with_batches(plan, reviewed, outer, None, emit, control, lifecycle)
}

pub fn record_with_batches(
    plan: &Value,
    reviewed: &Value,
    outer: Option<Instant>,
    mut batch: Option<&mut EmitBatch>,
    emit: &mut Emit,
    control: &mut dyn FnMut() -> Result<Option<String>>,
    lifecycle: &mut dyn FnMut(Lifecycle) -> Result<()>,
) -> Result<Value> {
    let preparation = Instant::now();
    let actual = preview(plan)?;
    ensure!(
        reviewed["admissible"] == true && actual["admissible"] == true,
        "required source unavailable"
    );
    let mut approved = reviewed.clone();
    if let Some(fields) = approved.as_object_mut() {
        fields.remove("rolling");
        fields.remove("project");
    }
    ensure!(
        crate::honors_preview(&approved, &actual),
        "target, plan or input changed before dispatch"
    );
    let deadline = Duration::from_millis(actual["preparation_ms"].as_u64().unwrap());
    let deadline = outer.map_or(deadline, |until| {
        deadline.min(until.saturating_duration_since(preparation))
    });
    let period = Duration::from_millis(actual["interval_ms"].as_u64().unwrap());
    let duration = Duration::from_millis(actual["duration_ms"].as_u64().unwrap());
    let mut scratch = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        scratch.permissions(fs::Permissions::from_mode(0o700));
    }
    let temp = scratch.prefix("hunin-").tempdir()?;
    let dir = temp.path();
    let mut sources: Vec<_> = actual["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|offer| Source::start(offer, dir))
        .collect::<Result<_>>()?;
    if let Some(sdk) = sources.iter_mut().find(|s| s.id == "sdk") {
        sdk.outputs = Outputs::declared(&actual);
    }
    #[cfg(target_os = "linux")]
    let (mut hardware, mut sampling) = (None, None);
    #[cfg(target_os = "linux")]
    for (index, source) in sources.iter().enumerate().filter(|(_, s)| s.enabled) {
        let offer = &actual["sources"][index];
        let key = match source.id.as_str() {
            "hardware" => "events",
            "linux.perf" if offer.get("sampling").is_some() => "sampling",
            _ => continue,
        };
        if key == "events" {
            hardware = Some(serde_json::from_value(offer[key].clone())?);
        } else {
            sampling = Some(serde_json::from_value(offer[key].clone())?);
        }
    }
    if plan.get("rolling").is_some() {
        batch = None;
        for source in &mut sources {
            source.original_stream = None;
        }
    }
    let gate = sources
        .iter()
        .position(|s| s.enabled && provider(&s.id).is_some_and(|p| p.hold));
    let gated = gate.is_some();
    let attach = actual["mode"] == "attach";
    let mut instances = BTreeMap::new();
    let mut family = (plan["descendants"] == true
        || actual["binding"]["peers"]
            .as_array()
            .is_some_and(|v| !v.is_empty()))
    .then(crate::processes::Family::default);
    for peer in actual["binding"]["peers"]
        .as_array()
        .unwrap()
        .iter()
        .chain(actual["binding"].get("target"))
    {
        let bound = platforms::sample(peer["pid"].as_u64().unwrap() as u32)?.instance;
        ensure!(json!(bound) == *peer, "target changed before attachment");
        instances.insert(bound.pid, bound);
    }
    let page = crate::sources::Page::bind(&actual["binding"], dir)?;
    let mut scripts = page.as_ref().and_then(crate::sources::Page::scripts);
    let mut safari = None;
    let command = if attach {
        None
    } else {
        Some(launch_command(plan, &actual, dir, &sources, page.as_ref())?)
    };
    #[cfg(target_os = "macos")]
    let (command, mac_unwind) = {
        let mut command = command;
        let mut unwind = None;
        if let Some(cmd) = &mut command
            && sources.iter().any(|s| s.enabled && s.id == "macos.unwind")
        {
            unwind = Some(platforms::unwind::Unwind::prepare(
                cmd,
                &actual["binding"],
                plan["inputs"].as_array().map_or(0, Vec::len),
            )?);
        }
        (command, unwind)
    };
    let unstarted = |status: &str, reason: &str| {
        json!({
            "status":status,"checks":[],"sources":[],"elapsed_ns":ns(preparation),
            "execution":{"mode":actual["mode"],"started":false,"released":false,
                "exited":false,"stop_reason":reason,"duration_ns":0}
        })
    };
    let timeout = || unstarted("failed", "preparation timeout");
    let mut pending_stop = || -> Result<Option<Value>> {
        while let Some(cmd) = control()? {
            if matches!(cmd.as_str(), "stop" | "terminate") {
                return Ok(Some(unstarted("stopped", &cmd)));
            }
            ensure!(cmd.starts_with('{'), "unknown control");
            crate::changes::refuse_before_release(&cmd, emit)?;
            if preparation.elapsed() >= deadline {
                return Ok(Some(timeout()));
            }
        }
        Ok(None)
    };
    if let Some(stopped) = pending_stop()? {
        return Ok(stopped);
    }
    let identity = cleanup::directory(dir)?;
    let expected = cleanup::outputs(&sources);
    let work = json!({"directory":dir,"directory_identity":identity,"mode":actual["mode"],
        "exit_outputs":expected,"state":"dispatching"});
    #[cfg(target_os = "macos")]
    let (work, trace_staging) = platforms::instruments::Staging::prepare(&mut sources, work)?;
    loop {
        if preparation.elapsed() >= deadline {
            return Ok(timeout());
        }
        match lifecycle(Lifecycle::Dispatch(work.clone())) {
            Ok(()) => break,
            Err(e) if e.is::<crate::ControlQueued>() => {
                if let Some(stopped) = pending_stop()? {
                    return Ok(stopped);
                }
            }
            Err(e) => return Err(e),
        }
    }
    if preparation.elapsed() >= deadline {
        return Ok(timeout());
    }
    #[cfg(windows)]
    let mut etw = platforms::Etw::arm(&mut sources, dir, &actual["sources"], &reviewed["sources"])?;
    #[cfg(windows)]
    if etw.is_some()
        && let Some(stopped) = pending_stop()?
    {
        return Ok(stopped);
    }
    if preparation.elapsed() >= deadline {
        return Ok(timeout());
    }
    let start = Instant::now();
    let expired = || !duration.is_zero() && start.elapsed() >= duration;
    // The host timestamp was read between these two session-clock reads.
    // All compatible sources share the same bracket, including combined runs.
    let anchor = platforms::python_clock().map(|stamp| (stamp, ns(start)));
    for source in sources.iter_mut().filter(|s| {
        matches!(
            s.id.as_str(),
            "python.wall"
                | "python.memory"
                | "python.calls"
                | "pypy.jit"
                | "linux.calls"
                | "linux.wall"
        )
    }) {
        source.clock_origin = anchor;
    }
    // Ruby's CLOCK_MONOTONIC differs from Mach absolute time across sleep.
    #[cfg(unix)]
    for source in sources
        .iter_mut()
        .filter(|s| matches!(s.id.as_str(), "ruby.wall" | "ruby.calls"))
    {
        source.clock_origin =
            platforms::clock_ns(libc::CLOCK_MONOTONIC).map(|stamp| (stamp, ns(start)));
    }
    let mut child = if let Some(mut command) = command {
        let remaining = deadline.saturating_sub(preparation.elapsed()).as_millis();
        if remaining == 0 {
            return Ok(timeout());
        }
        if gated {
            command.env("HUNIN_PREPARATION_MS", remaining.to_string());
        }
        Some(command.spawn()?)
    } else {
        None
    };
    let outputs = child.as_mut().map(|child| {
        [
            (
                "stdout",
                Output::drain(child.stdout.take().expect("configured stdout pipe")),
            ),
            (
                "stderr",
                Output::drain(child.stderr.take().expect("configured stderr pipe")),
            ),
        ]
    });
    let pid = child
        .as_ref()
        .map(|c| c.id())
        .unwrap_or_else(|| plan["pid"].as_u64().unwrap() as u32);
    if plan.get("stdin").is_some() {
        // The launched process already inherited its open input descriptor.
        let _ = fs::remove_file(dir.join("stdin"));
    }
    let receiver = page.map(|page| page.serve(pid));
    if !attach && let Ok(s) = platforms::sample(pid) {
        instances.insert(pid, s.instance);
    }
    // A very short child may have exited before the first OS read. It still
    // has an execution and may have left a report via its private channel.
    let target = instances
        .get(&pid)
        .map(|p| p.id())
        .unwrap_or_else(|| format!("unresolved:{pid}"));
    #[cfg(windows)]
    if let Some(etw) = etw.as_mut() {
        etw.bind(
            instances.get(&pid),
            anchor,
            &actual["binding"]["inputs"],
            plan["inputs"].as_array().map_or(0, Vec::len),
        );
    }
    #[cfg(target_os = "linux")]
    let bind_symbols = |sources: &mut [Source], root: Option<&Instance>| {
        let use_maps = sources.iter().any(|s| s.enabled && s.id == "linux.images");
        let count = plan["inputs"].as_array().map_or(0, Vec::len);
        let inputs = actual["binding"]["inputs"]
            .as_array()
            .and_then(|s| s.get(..count))
            .unwrap_or_default();
        for source in sources.iter_mut().filter(|s| {
            s.enabled
                && (matches!(s.id.as_str(), "linux.wall" | "linux.calls")
                    || (s.id == "linux.perf" && use_maps))
        }) {
            if let Err(e) = root
                .context("missing target lifetime")
                .and_then(|root| source.symbols.bind(root, inputs))
            {
                source.symbols.unavailable(e);
            }
        }
    };
    #[cfg(target_os = "linux")]
    if !gated {
        bind_symbols(&mut sources, instances.get(&pid));
    }
    #[cfg(target_os = "linux")]
    let mut perf = platforms::perf::Perf::arm(
        &mut sources,
        instances.get(&pid),
        anchor,
        period.as_nanos() as u64,
        sampling,
    );
    let mut document = crate::sources::browsers::attach::Attachment::arm(
        &mut sources,
        instances.get(&pid),
        &actual["binding"]["browser_context"],
        start,
        (preparation + deadline).min(start + duration),
        emit,
    );
    let native = sources
        .iter()
        .position(|source| source.enabled && source.id == "macos.sample");
    let start_sample = |sources: &mut [Source], root: Option<&Instance>| {
        let index = native?;
        match root
            .context("missing root binding")
            .and_then(|instance| platforms::observer::Observer::start(instance, dir))
        {
            Ok(instrument) => Some(instrument),
            Err(error) => {
                sources[index].reject(error);
                None
            }
        }
    };
    let mut native_waiting =
        gated && (native.is_some() || sources.iter().any(|s| s.enabled && s.id == "linux.unwind"));
    let mut observer = if native_waiting {
        None
    } else {
        start_sample(&mut sources, instances.get(&pid))
    };
    #[cfg(target_os = "macos")]
    let mut instruments = platforms::instruments::Instruments::arm(
        &mut sources,
        instances.get(&pid),
        &actual,
        trace_staging,
    );
    let mut released = !gated;
    let mut released_ns = if released { Some(0) } else { None };
    let mut version = None;
    let mut end = None;
    let mut next = Duration::ZERO;
    let mut alive_through = 0;
    let mut snapshots = crate::changes::Snapshots::default();
    #[cfg(target_os = "macos")]
    {
        snapshots.unwind = mac_unwind;
    }
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ))]
    if sources.iter().any(|s| s.enabled && s.id == "linux.unwind") {
        let count = plan["inputs"].as_array().map_or(0, Vec::len);
        snapshots.unwind.inputs = actual["binding"]["inputs"]
            .as_array()
            .and_then(|s| s.get(..count))
            .unwrap_or_default()
            .to_vec();
    }
    #[cfg(target_os = "linux")]
    if let Some(events) = hardware {
        snapshots.counters.events.selected = events;
    }
    let mut cleanup = None;
    let mut journal_error = lifecycle(Lifecycle::Observing(
        json!({"state":"observing","pid":pid,"target":target}),
    ))
    .err();
    let reason = 'observe: loop {
        if let Some(attachment) = &mut document
            && attachment.disconnected(&mut sources, emit)
        {
            document = None;
        }
        if let Some(child) = child.as_mut() {
            let checked = ns(start);
            end = child.try_wait()?;
            if end.is_some() {
                break "exit".to_owned();
            }
            alive_through = checked;
        }
        if let (Some(index), Some(instrument)) = (native, observer.as_mut())
            && let Err(error) = instrument.poll()
        {
            sources[index].reject(error);
            observer = None;
        }
        #[cfg(target_os = "macos")]
        let observer_ready = instruments
            .as_mut()
            .is_none_or(|tool| tool.poll(&mut sources, ns(start), emit));
        #[cfg(not(target_os = "macos"))]
        let observer_ready = true;
        let mut stop = match journal_error.take().map_or_else(&mut *control, Err) {
            Ok(cmd) => cmd,
            Err(e) => Some(format!("control failed: {e}")),
        };
        if let Some(cmd) = stop.as_deref().filter(|s| s.starts_with('{')) {
            let result = if released {
                crate::changes::LiveSources {
                    root: instances.get(&pid),
                    sources: &mut sources,
                    snapshots: &mut snapshots,
                    start,
                    deadline,
                }
                .update(cmd, emit)
            } else {
                crate::changes::refuse_before_release(cmd, emit)
            };
            stop = result.err().map(|e| format!("control failed: {e}"));
        }
        // A queued termination must still kill the owned child when the
        // same poll also reaches a preparation or observation deadline.
        if stop.is_none() {
            if !released && sources.iter().any(|s| s.failed_required()) {
                stop = Some("required source preparation failed".into());
            } else if !released && preparation.elapsed() >= deadline {
                stop = Some("preparation timeout".into())
            } else if expired() {
                stop = Some("duration".into())
            }
        }
        if let Some(reason) = stop {
            if (!released || reason == "terminate")
                && let Some(child) = child.as_mut()
            {
                // Child owns the process handle (or an unreaped Unix child).
                (end, cleanup) = stop_owned(child, &actual["binding"])?;
            }
            break reason;
        }
        if start.elapsed() >= next {
            let tick = ns(start);
            if let Some(source) = sources.iter_mut().find(|s| s.id == "process" && s.enabled) {
                source.sampling_tick(tick, tick, period.as_nanos() as u64);
                // Check the root before extending the group or reporting a
                // peer. PID order must not decide which process is observed.
                let poll_expired = || expired() || (!released && preparation.elapsed() >= deadline);
                let mut pending = vec![pid];
                while let Some(id) = pending.pop() {
                    if poll_expired() {
                        if let Some(family) = &mut family {
                            let unread = if id == pid {
                                instances.len()
                            } else {
                                pending.len() + 1
                            };
                            family.interrupted(source, unread);
                        }
                        break;
                    }
                    let Some(instance) = instances.get_mut(&id) else {
                        break;
                    };
                    let before = ns(start);
                    match platforms::sample(id).and_then(|s| {
                        instance.verify(&s.instance)?;
                        Ok(s)
                    }) {
                        Ok(s) => {
                            if id == pid {
                                alive_through = before;
                            }
                            let at = ns(start);
                            let mut readings = Vec::with_capacity(3);
                            if instance.image != s.instance.image
                                || instance.image_id != s.instance.image_id
                            {
                                readings.push(
                                    json!({"kind":"event","name":"image_changed","target":instance.id(),"pid":id,
                                        "previous_image":instance.image,"previous_image_id":instance.image_id,
                                        "image":s.instance.image,"image_id":s.instance.image_id,
                                        "boundary":"first observed with new image"}),
                                );
                                *instance = s.instance.clone();
                            }
                            for mut row in s.rows() {
                                if actual["binding"].get("safari").is_some() {
                                    row["process_role"] = json!(if id == pid {
                                        "WebDriver coordinator"
                                    } else {
                                        "shared Safari application, excludes WebContent"
                                    });
                                }
                                readings.push(row);
                            }
                            if let Some(family) = &family {
                                for row in &mut readings {
                                    family.annotate(pid, id, row);
                                }
                            }
                            source.publish_snapshots(readings, before, at, &mut batch, emit);
                        }
                        Err(e) => {
                            if id == pid
                                && let Some(status) = exit_during_read(&e, child.as_mut())?
                            {
                                end = Some(status);
                                break 'observe "exit".into();
                            }
                            if let Some(family) = &mut family {
                                let mut event = json!({"kind":"event","name":"process_lost",
                                    "target":instance.id(), "pid":id, "reason":e.to_string(),
                                    "boundary":"first failed lifetime check. Exact exit unknown"});
                                family.annotate(pid, id, &mut event);
                                family.lost(id);
                                source.publish_snapshots(
                                    [event],
                                    before,
                                    ns(start),
                                    &mut batch,
                                    emit,
                                );
                            }
                            instances.remove(&id);
                            source.reject(format!("lost process {id}: {e}"));
                            continue;
                        }
                    }
                    if id == pid {
                        if plan["descendants"] == true
                            && let Some(family) = &mut family
                            && !family.follow(&mut instances, source, start, poll_expired)
                        {
                            family.interrupted(source, instances.len() - 1);
                            break;
                        }
                        pending.extend(
                            instances
                                .keys()
                                .rev()
                                .copied()
                                .filter(|&other| other != pid),
                        );
                    }
                }
            } else if attach && let Some(inst) = instances.get(&pid) {
                let checked = ns(start);
                if platforms::sample(pid)
                    .and_then(|s| inst.verify(&s.instance))
                    .is_err()
                {
                    instances.remove(&pid);
                } else {
                    alive_through = checked;
                }
            }
            if attach && !instances.contains_key(&pid) {
                break "target lost".into();
            }
            // A previous read or commit can consume the remaining interval.
            // Return to the control check before arming any more probes.
            if expired() {
                continue;
            }
            #[cfg(target_os = "linux")]
            if let Some(perf) = perf.as_mut() {
                perf.poll(&mut sources, ns(start), &mut batch, emit, false);
            }
            if let Some(root) = instances.get(&pid) {
                for source in sources
                    .iter_mut()
                    .filter(|s| s.enabled && s.periodic() && s.id != "process")
                {
                    if expired() {
                        continue 'observe;
                    }
                    if !released && source.id == "macos.unwind"
                        || native_waiting && source.id == "linux.unwind"
                    {
                        continue;
                    }
                    let before = ns(start);
                    source.sampling_tick(tick, before, period.as_nanos() as u64);
                    let readings = snapshots.read(&source.id, root);
                    let at = ns(start);
                    match readings {
                        Err(e) => {
                            if let Some(status) = exit_during_read(&e, child.as_mut())? {
                                end = Some(status);
                                break 'observe "exit".into();
                            }
                            source.reject(e);
                            source.enabled = false;
                        }
                        Ok(mut rows) => {
                            for row in &mut rows {
                                if matches!(
                                    source.id.as_str(),
                                    "linux.host"
                                        | "macos.host"
                                        | "macos.disk"
                                        | "linux.disk"
                                        | "macos.vm"
                                        | "linux.vm"
                                        | "windows.vm"
                                ) && row["scope"] == "system"
                                {
                                    row["target"] = row["host_id"].clone();
                                } else if source.id == "linux.cgroup" {
                                    row["member_pid"] = json!(pid);
                                    row["member"] = json!(target);
                                    row["target"] = row["group_id"].clone();
                                } else {
                                    row["pid"] = json!(pid);
                                    row["target"] = json!(target);
                                }
                                if source.id == "threads" {
                                    row["scope"] = json!("thread")
                                }
                                if matches!(
                                    row["name"].as_str(),
                                    Some(
                                        "io_incomplete"
                                            | "sockets_incomplete"
                                            | "disk_incomplete"
                                            | "vm_incomplete"
                                            | "unwind_incomplete"
                                    )
                                ) {
                                    source.reject(
                                        row["reason"]
                                            .as_str()
                                            .unwrap_or("incomplete platform snapshot"),
                                    );
                                }
                                if row["name"] == "counter_unavailable" {
                                    source.reject(
                                        row["reason"].as_str().unwrap_or("counter unavailable"),
                                    );
                                }
                                if row["name"] == "thread_unavailable" {
                                    source.reject("partial thread enumeration");
                                }
                            }
                            source.publish_snapshots(rows, before, at, &mut batch, emit);
                        }
                    }
                }
            }
            next = Duration::from_nanos(tick) + period;
        }
        if !released && sources.iter().any(|s| s.failed_required()) {
            continue;
        }
        if !released
            && observer_ready
            && let Ok((bytes, false)) = original(&dir.join("ready"), 4096)
            && !bytes.is_empty()
        {
            // A known unarmed helper can request optional withdrawal. Treat
            // an incomplete notification as pending, never as readiness.
            if bytes.starts_with(b"!") && !bytes.ends_with(b"\n") {
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            // Interpreters can exec a launcher or change mappings during
            // startup. Arm at the helper fence and complete the first Linux
            // read with the workload still held. Recheck controls, deadlines
            // and required source failures before issuing the release token.
            if native_waiting {
                native_waiting = false;
                observer = start_sample(&mut sources, instances.get(&pid));
                next = Duration::ZERO;
                continue;
            }
            // The loader has mapped startup shared objects at this gate.
            #[cfg(target_os = "linux")]
            if version.is_none() {
                bind_symbols(&mut sources, instances.get(&pid));
            }
            let message = String::from_utf8_lossy(&bytes);
            let ready_ns = ns(start);
            let helper = &mut sources[gate.expect("held launch")];
            let withdrawal = if let Some(notice) = message.strip_prefix('!') {
                let Some((_, reason)) =
                    notice.trim_end().split_once(' ').filter(|(name, reason)| {
                        *name == helper.id && helper.optional() && !reason.is_empty()
                    })
                else {
                    (end, cleanup) = stop_owned(child.as_mut().unwrap(), &actual["binding"])?;
                    helper.reject("invalid or unauthorized preparation withdrawal");
                    break "helper unavailable".into();
                };
                Some(reason)
            } else {
                version = Some(message.to_string());
                None
            };
            if let Some(reason) = match control() {
                Ok(v) => v,
                Err(e) => Some(e.to_string()),
            } {
                if reason.starts_with('{')
                    && crate::changes::refuse_before_release(&reason, emit).is_ok()
                {
                    continue;
                }
                let c = child.as_mut().unwrap();
                (end, cleanup) = stop_owned(c, &actual["binding"])?;
                break reason;
            }
            if preparation.elapsed() >= deadline {
                continue;
            }
            #[cfg(target_os = "macos")]
            if let Some(unwind) = snapshots.unwind.as_ref()
                && let Err(error) = instances
                    .get(&pid)
                    .context("missing stack helper lifetime")
                    .and_then(|root| unwind.ready(root, &message))
            {
                (end, cleanup) = stop_owned(child.as_mut().unwrap(), &actual["binding"])?;
                helper.reject(&error);
                break format!("stack helper unavailable: {error}");
            }
            if actual["binding"]["safari"]["process"] == true && safari.is_none() {
                match crate::sources::browsers::safari_target(dir) {
                    Ok(browser) => {
                        safari = Some(browser.clone());
                        instances.insert(browser.pid, browser);
                    }
                    Err(error) => {
                        let c = child.as_mut().unwrap();
                        (end, cleanup) = stop_owned(c, &actual["binding"])?;
                        break format!("Safari target unavailable: {error}");
                    }
                }
            }
            // Serialize the decision with stop/terminate under the project
            // writer. An authorization alone cannot confirm token delivery.
            if let Err(error) = lifecycle(Lifecycle::Releasing) {
                if error.is::<crate::ControlQueued>() {
                    continue;
                }
                (end, cleanup) = stop_owned(child.as_mut().unwrap(), &actual["binding"])?;
                break format!("release authorization failed: {error}");
            }
            if preparation.elapsed() >= deadline || expired() {
                continue;
            }
            if let Some(reason) = withdrawal {
                helper.decline(reason);
            } else {
                helper.ready(ready_ns);
            }
            let release = File::create_new(dir.join("go")).and_then(|mut f| {
                if preparation.elapsed() >= deadline || expired() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "preparation expired",
                    ));
                }
                f.write_all(b"release")
            });
            if let Err(error) = release {
                let c = child.as_mut().unwrap();
                (end, cleanup) = stop_owned(c, &actual["binding"])?;
                break format!("release failed: {error}");
            }
            released = true;
            released_ns = Some(ns(start));
        }
        for source in &mut sources {
            source.drain(pid, &target, ns(start), false, &mut batch, emit)
        }
        thread::sleep(
            next.saturating_sub(start.elapsed())
                .min(Duration::from_millis(5)),
        );
    };
    let duration_ns = ns(start);
    let observed_until = if duration.is_zero() {
        duration_ns
    } else {
        duration_ns.min(duration.as_nanos() as u64)
    };
    for source in &mut sources {
        source.close_sampling(alive_through, observed_until);
    }
    if !released && let Some(index) = gate {
        sources[index].reject(format!("held workload not released: {reason}"));
    }
    if let Some(attachment) = document {
        attachment.close(&mut sources, start, emit);
    }
    #[cfg(target_os = "linux")]
    if let Some(mut perf) = perf {
        perf.poll(&mut sources, duration_ns, &mut batch, emit, true);
    }
    #[cfg(windows)]
    if let Some(etw) = etw {
        etw.close(&mut sources, duration_ns, emit);
    }
    #[cfg(target_os = "macos")]
    let trace_cleanup = instruments.and_then(|tool| tool.close(&mut sources, start, emit));
    drop(receiver);
    for source in &mut sources {
        source.drain(pid, &target, ns(start), true, &mut batch, emit);
    }
    let exited = end.is_some();
    if let (Some(index), Some(instrument)) = (native, observer.as_mut())
        && let Err(error) = instrument.close(exited)
    {
        sources[index].reject(error);
        observer = None;
    }
    #[cfg(target_os = "macos")]
    let sample_target = observer
        .as_ref()
        .filter(|v| v.verified)
        .map(|_| target.as_str());
    drop(observer);
    let mut execution = json!({"pid":pid,"target":target,"mode":actual["mode"],"started":true,"exited":exited,"exit_code":end.and_then(|s|s.code()),"signal":signal(end),"duration_ns":duration_ns,
        "duration_scope":"observation start through stop or observed exit","released":released,"released_ns":released_ns,"runtime":version,"stop_reason":reason,"cleanup_error":cleanup});
    #[cfg(target_os = "macos")]
    if let Some(cleanup) = trace_cleanup {
        execution["instruments_cleanup"] = cleanup;
    }
    execution["clock_anchor"] = json!(anchor.map(|(stamp, bound)| json!({
        "clock":match std::env::consts::OS {
            "macos"=>"mach_absolute_time", "linux"=>"CLOCK_MONOTONIC",
            "windows"=>"QueryPerformanceCounter", _=>"unknown"
        },
        "host_ns":stamp, "session_lower_ns":0, "session_upper_ns":bound,
        "drift_bound_ns":null
    })));
    if actual["binding"].get("safari").is_some() {
        execution["process_scope"] = actual["binding"]["safari"]["scope"].clone();
        execution["browser"] = json!(safari);
        execution["stdout_scope"] =
            json!("loaded automation document body.innerText followed by newline");
    }
    if let Some(family) = family {
        execution["process_membership"] = family.summary(&instances);
    }
    if let Some(pipes) = outputs {
        for (name, pipe) in pipes {
            pipe.report(&mut execution, name, exited);
        }
    }
    let outputs = sources
        .iter_mut()
        .find(|s| s.id == "sdk")
        .map(|s| std::mem::take(&mut s.outputs))
        .unwrap_or_default();
    let results: Vec<_> = sources
        .into_iter()
        .map(|s| {
            s.finish(dir, pid, exited, ns(start), &mut |source, mut row| {
                #[cfg(target_os = "macos")]
                if source == "macos.sample"
                    && let Some(artifact) = row.get_mut("artifact")
                    && let Some(bindings) = platforms::observer::debug_bindings(
                        &actual["binding"]["inputs"],
                        plan["inputs"].as_array().map_or(0, Vec::len),
                        sample_target,
                        pid,
                    )
                {
                    artifact["bindings"] = bindings;
                }
                if matches!(source, "chromium.trace" | "firefox.profile")
                    && let Some(artifact) = row.get_mut("artifact")
                    && let Some(bindings) = scripts.take()
                {
                    artifact["bindings"] = bindings;
                }
                emit(source, row)
            })
        })
        .collect();
    let checks = checks(plan, &execution, &outputs, &results);
    let failed = results
        .iter()
        .any(|s| s["required"] == true && s["status"] != "complete");
    let status = if !released
        || checks.iter().any(|c| c["passed"] != true)
        || exited && execution["exit_code"] != 0 && plan["checks"].get("exit_code").is_none()
    {
        "failed"
    } else if reason != "exit" {
        "stopped"
    } else if failed
        || execution["stdout_truncated"] == true
        || execution["stderr_truncated"] == true
    {
        "partial"
    } else {
        "complete"
    };
    if !exited && let Some(child) = child {
        // On early stop leave the producer its output directory until exit.
        let keep = temp.keep();
        execution["pending_cleanup"] = json!(keep);
        lifecycle(Lifecycle::Pending(Cleanup::new(
            child, keep, identity, expected,
        )))?;
    } else if let Err(e) = temp.close() {
        execution["cleanup_error"] = json!(e.to_string())
    }
    Ok(
        json!({"status":status,"checks":checks,"execution":execution,"sources":results,"elapsed_ns":ns(start)}),
    )
}

static CLEANUP: std::sync::Mutex<Vec<thread::JoinHandle<()>>> = std::sync::Mutex::new(vec![]);

/// A worker waits here only after publishing every recording closure.
pub fn drain_cleanup() {
    let pending = std::mem::take(&mut *CLEANUP.lock().unwrap());
    for job in pending {
        let _ = job.join();
    }
}
