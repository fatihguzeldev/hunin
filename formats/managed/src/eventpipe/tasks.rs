//! TPL task ids are local to a process. The same thread can execute nested
//! tasks, and a wait names its target, not the task executing on the thread.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

type Process = (u64, u64); // OS id, recording-local ETLX index
type Worker = (Process, u64, u64);
type Task = (Process, u64);

fn positive(value: &Value) -> Option<u64> {
    value.as_u64().filter(|&id| id != 0)
}

fn process(e: &Value) -> Option<Process> {
    Some((positive(&e["process"])?, e["process_index"].as_u64()?))
}

fn worker(e: &Value) -> Option<Worker> {
    Some((
        process(e)?,
        positive(&e["thread"])?,
        e["thread_index"].as_u64()?,
    ))
}

fn task_id(e: &Value, phase: &str) -> Option<u64> {
    let field = if phase == "continuation scheduled" {
        "ContinuationId"
    } else {
        "TaskID"
    };
    positive(&e["payload"][field])
}

fn phase(e: &Value) -> Option<&'static str> {
    if e["provider"] != "System.Threading.Tasks.TplEventSource"
        || e["provider_guid"] != "2e5dba47-a3d2-4d16-8ee0-6671ffdcd7b5"
    {
        return None;
    }
    Some(match (e["event_id"].as_u64()?, e["name"].as_str()?) {
        (7, "TaskScheduled/Send") => "scheduled",
        (8, "TaskExecute/Start") => "execution start",
        (9, "TaskExecute/Stop") => "execution stop",
        (10, "TaskWait/Send") => "wait requested",
        (11, "TaskWait/Stop") => "wait end",
        (12, "AwaitTaskContinuationScheduled/Send") => "continuation scheduled",
        (13, "TaskWaitContinuationComplete") => "continuation complete",
        (14, "TraceOperation/Start") => "operation start",
        (15, "TraceOperation/Stop") => "operation stop",
        (19, "TaskWaitContinuationStarted") => "continuation start",
        _ => return None,
    })
}

fn elapsed(start: &Value, end: &Value) -> Option<(u64, u64)> {
    let delta = end["time_ns"]
        .as_i64()?
        .checked_sub(start["time_ns"].as_i64()?)?;
    let error = start["uncertainty_ns"]
        .as_u64()?
        .checked_add(end["uncertainty_ns"].as_u64()?)?;
    (delta > 0 && delta as u64 > error).then_some((delta as u64, error))
}

#[derive(Default)]
struct Pair<'a> {
    start: Option<&'a Value>,
    end: Option<&'a Value>,
    duplicate: bool,
}

impl<'a> Pair<'a> {
    fn observe(&mut self, e: &'a Value, start: bool) {
        let slot = if start {
            &mut self.start
        } else {
            &mut self.end
        };
        self.duplicate |= slot.replace(e).is_some();
    }

    fn boundaries(&self, same_worker: bool) -> Option<(&'a Value, &'a Value)> {
        let (start, end) = (self.start?, self.end?);
        let (first, last) = (worker(start)?, worker(end)?);
        (!self.duplicate && (!same_worker || first == last)).then_some((start, end))
    }

    fn duration(
        &self,
        row: &mut Value,
        same_worker: bool,
        name: &str,
        reference: &str,
    ) -> Option<&'a Value> {
        let (start, end) = self.boundaries(same_worker)?;
        let (duration, error) = elapsed(start, end)?;
        row[reference] = start["id"].clone();
        row[format!("{name}_ns")] = json!(duration);
        row[format!("{name}_uncertainty_ns")] = json!(error);
        Some(start)
    }
}

#[derive(Default)]
struct Executions<'a> {
    active: Vec<u64>,
    // Task executing immediately after each start/stop, including when an
    // inline task returns to its caller.
    boundaries: Vec<(&'a Value, Option<u64>)>,
    broken: bool,
}

#[derive(Default)]
pub(super) struct Tasks<'a> {
    schedules: BTreeMap<Task, Pair<'a>>,
    executions: BTreeMap<Task, Pair<'a>>,
    waits: BTreeMap<(Task, u64), Pair<'a>>,
    continuations: BTreeMap<Task, Pair<'a>>,
    workers: BTreeMap<Worker, Executions<'a>>,
    unbound: BTreeSet<(u64, u64)>,
}

impl<'a> Tasks<'a> {
    pub fn index(events: &'a [Value], ordered: bool) -> Self {
        let mut tasks = Self::default();
        if !ordered {
            return tasks;
        }
        for e in events {
            let Some(phase) = phase(e) else { continue };
            let id = task_id(e, phase);
            if matches!(phase, "execution start" | "execution stop")
                && (worker(e).is_none() || id.is_none())
            {
                // An unbound inline execution can hide the current task
                // even when the enclosing task has two good boundaries.
                let (Some(pid), Some(tid)) = (positive(&e["process"]), positive(&e["thread"]))
                else {
                    return Self::default();
                };
                tasks.unbound.insert((pid, tid));
            }
            let (Some(process), Some(id)) = (process(e), id) else {
                continue;
            };
            let p = &e["payload"];
            let key = (process, id);
            match phase {
                "scheduled" | "execution start" => tasks
                    .schedules
                    .entry(key)
                    .or_default()
                    .observe(e, phase == "scheduled"),
                "wait requested" | "wait end" => {
                    if let Some(origin) = p["OriginatingTaskID"].as_u64() {
                        tasks
                            .waits
                            .entry((key, origin))
                            .or_default()
                            .observe(e, phase == "wait requested");
                    }
                }
                "continuation scheduled" | "continuation start" => tasks
                    .continuations
                    .entry(key)
                    .or_default()
                    .observe(e, phase == "continuation scheduled"),
                _ => {}
            }
            if matches!(phase, "execution start" | "execution stop") {
                let start = phase == "execution start";
                tasks.executions.entry(key).or_default().observe(e, start);
                if let Some(w) = worker(e) {
                    let state = tasks.workers.entry(w).or_default();
                    if start {
                        state.active.push(id);
                    } else if state.active.pop() != Some(id) {
                        state.broken = true;
                    }
                    state.boundaries.push((e, state.active.last().copied()));
                }
            }
        }
        tasks
    }

    fn sample(&self, e: &Value, row: &mut Value) -> Option<()> {
        if e["provider_guid"] != "3c530d44-97ae-513a-1e6d-783e8f8e03a9" || e["event_id"] != 0 {
            return None;
        }
        let w @ (process @ (pid, _), tid, thread_index) = worker(e)?;
        let state = self.workers.get(&w)?;
        if state.broken || !state.active.is_empty() || self.unbound.contains(&(pid, tid)) {
            return None;
        }
        let time = e["time_ns"].as_i64()?;
        let i = state
            .boundaries
            .partition_point(|(b, _)| b["time_ns"].as_i64() < Some(time));
        let (before, id) = *state.boundaries.get(i.checked_sub(1)?)?;
        let (after, _) = *state.boundaries.get(i)?;
        elapsed(before, e)?;
        elapsed(e, after)?;
        let id = id?;
        let (start, stop) = self.executions.get(&(process, id))?.boundaries(true)?;
        elapsed(start, e)?;
        elapsed(e, stop)?;
        row["execution_task"] = json!(id);
        row["task_start_event"] = start["id"].clone();
        row["task_stop_event"] = stop["id"].clone();
        row["links"] = json!([{"from":{"worker":tid},"to":{"task":id},"type":"sample within task execution",
            "authority":"derived","thread_index":thread_index,"start_event":start["id"],"stop_event":stop["id"]}]);
        Some(())
    }

    fn intervals(&self, phase: &str, id: u64, e: &Value, row: &mut Value) -> Option<()> {
        let key = (process(e)?, id);
        match phase {
            "execution start" => {
                let begin = self.schedules.get(&key)?.duration(
                    row,
                    false,
                    "schedule_to_start",
                    "scheduled_event",
                )?;
                row["scheduling_worker"] = begin["thread"].clone();
                row["scheduling_thread_index"] = begin["thread_index"].clone();
            }
            "execution stop" => {
                self.executions.get(&key)?.duration(
                    row,
                    true,
                    "task_execution_elapsed",
                    "task_start_event",
                )?;
            }
            "wait end" => {
                let origin = e["payload"]["OriginatingTaskID"].as_u64()?;
                let pair = self.waits.get(&(key, origin))?;
                if pair.start?["payload"]["Behavior"] == 1 {
                    pair.duration(row, true, "task_wait_elapsed", "wait_start_event")?;
                }
            }
            "continuation start" => {
                self.continuations.get(&key)?.duration(
                    row,
                    false,
                    "continuation_schedule_to_start",
                    "continuation_scheduled_event",
                )?;
            }
            _ => {}
        }
        Some(())
    }

    pub fn project(&self, e: &Value, row: &mut Value) {
        for field in ["process_index", "thread_index"] {
            if e[field].is_u64() {
                row[field] = e[field].clone();
            }
        }
        if row["kind"] == "eventpipe.sample" {
            if self.sample(e, row).is_some() {
                row["context"] = json!(format!("etlx-process:{}", e["process_index"]));
            }
            return;
        }
        let Some(phase) = phase(e) else { return };
        let p = &e["payload"];
        let Some(id) = task_id(e, phase) else {
            return;
        };
        row["task_phase"] = json!(phase);
        if let Some((_, index)) = process(e) {
            row["context"] = json!(format!("etlx-process:{index}"));
        }
        for (native, key) in [
            ("OriginatingTaskID", "originating_task"),
            ("OriginatingTaskSchedulerID", "scheduler"),
            ("CreatingTaskID", "creating_task"),
            ("ContinueWithTaskID", "continuation_task"),
        ] {
            if let Some(value) = positive(&p[native]) {
                row[key] = json!(value);
            }
        }
        self.intervals(phase, id, e, row);
        let mut links = vec![];
        let target = if phase == "continuation complete" {
            // The runtime also emits this event after synchronous waits,
            // using the awaited task id. Do not infer a continuation id.
            row["wait_completion_id"] = json!(id);
            json!({"wait_completion":id})
        } else if phase.starts_with("continuation") {
            row["continuation_id"] = json!(id);
            json!({"continuation":id})
        } else {
            row["task"] = json!(id);
            json!({"task":id})
        };
        let mut link = |from: Value, to: &Value, name: &str| {
            links.push(json!({"from":from,"to":to,"type":name,"authority":"observed"}));
        };
        let relation = match phase {
            "scheduled" => {
                if let Some(origin) = positive(&p["OriginatingTaskID"]) {
                    link(json!({"task":origin}), &target, "scheduled task");
                }
                if let Some(creator) = positive(&p["CreatingTaskID"]) {
                    link(json!({"task":creator}), &target, "creating task");
                }
                "scheduled task"
            }
            "execution start" => "started task",
            "execution stop" => {
                if p["IsExceptional"].is_boolean() {
                    row["exceptional"] = p["IsExceptional"].clone();
                }
                "stopped task"
            }
            "wait requested" | "wait end" => {
                row["awaited_task"] = json!(id);
                if phase == "wait requested" {
                    row["wait_behavior"] = json!(match p["Behavior"].as_u64() {
                        Some(1) => "synchronous",
                        Some(2) => "asynchronous",
                        _ => "unknown",
                    });
                    if let Some(origin) = positive(&p["OriginatingTaskID"]) {
                        link(json!({"task":origin}), &target, phase);
                    }
                    if let Some(next) = positive(&p["ContinueWithTaskID"]) {
                        link(target.clone(), &json!({"task":next}), "continuation task");
                    }
                }
                phase
            }
            "continuation scheduled" => {
                if let Some(origin) = positive(&p["OriginatingTaskID"]) {
                    link(json!({"task":origin}), &target, phase);
                }
                phase
            }
            _ => phase,
        };
        if let Some(tid) = positive(&e["thread"]) {
            link(json!({"worker":tid}), &target, relation);
            links.last_mut().unwrap()["thread_index"] = e["thread_index"].clone();
        }
        if !links.is_empty() {
            row["links"] = Value::Array(links);
        }
    }
}
