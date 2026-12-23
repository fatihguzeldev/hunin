// Each observed lifetime owns a non-inheriting perf event ring. Recheck
// /proc between open and enable. A recycled TID gets a new ring and cannot
// complete an interval started by its previous owner.
mod record;
mod ring;

use super::{Instance, events::Sampling, fs, sample, stat_path};
use crate::stream::{Emit, EmitBatch, Pending, Source};
use anyhow::{Context, Result, ensure};
use record::Trace;
use ring::Ring;
use serde_json::{Value, json};
use std::collections::BTreeMap;

struct Task {
    tid: u32,
    birth: u64,
    ring: Ring,
    trace: Trace,
    can_resolve: bool,
}

pub(crate) struct Perf {
    root: Instance,
    tasks: BTreeMap<u32, Task>,
    processors: Value,
    source: usize,
    clock: (u64, u64),
    period: u64,
    sampling: Option<Sampling>,
}

impl Task {
    fn open(
        root: &Instance,
        tid: u32,
        birth: u64,
        period: u64,
        sampling: Option<&Sampling>,
    ) -> Result<Self> {
        let ring = Ring::open(tid, period, sampling)?;
        let path = format!("/proc/{}/task/{tid}/stat", root.pid);
        ensure!(
            stat_path(path.as_ref())?.birth == birth,
            "perf task changed"
        );
        root.verify(&sample(root.pid)?.instance)?;
        ring.enable(true)?;
        Ok(Self {
            tid,
            birth,
            ring,
            trace: Trace::new(sampling),
            can_resolve: true,
        })
    }

    fn read(&mut self, pid: u32, origin: u64, mut publish: impl FnMut(Value, bool)) -> Result<()> {
        let bytes = self.ring.take()?;
        let mut records = bytes.as_slice();
        while !records.is_empty() {
            let row = self.trace.next(&mut records, pid, self.tid, origin)?;
            if row["exec"] == true || row["lost"] == true {
                self.can_resolve = false;
            }
            publish(row, self.can_resolve);
        }
        Ok(())
    }
}

impl Perf {
    pub fn arm(
        sources: &mut [Source],
        root: Option<&Instance>,
        anchor: Option<(u64, u64)>,
        interval_ns: u64,
        sampling: Option<Sampling>,
    ) -> Option<Self> {
        let source = sources
            .iter()
            .position(|s| s.enabled && s.id == "linux.perf")?;
        let (Some(root), Some(clock)) = (root, anchor) else {
            sources[source].reject("missing perf lifetime or CLOCK_MONOTONIC anchor");
            return None;
        };
        Some(Self {
            root: root.clone(),
            tasks: BTreeMap::new(),
            processors: super::events::topology::inventory()["processors"].take(),
            source,
            clock,
            period: interval_ns,
            sampling,
        })
    }

    fn observe(
        &self,
        task: &mut Task,
        close: bool,
        source: &mut Source,
        at: u64,
        batch: &mut Option<&mut EmitBatch>,
        emit: &mut Emit,
    ) {
        if close && let Err(e) = task.ring.enable(false) {
            source.reject(e);
        }
        let tid = task.tid;
        let worker = format!("{tid}:{}", task.birth);
        // Batch only this ring read, preserving kernel timestamps and
        // publishing the closing summary independently of any failed batch.
        let mut pending = batch.as_deref_mut().map(Pending::new);
        let mut publish = |source: &mut Source, mut row: Value, pending: Option<&mut Pending>| {
            row["pid"] = json!(self.root.pid);
            row["target"] = json!(self.root.id());
            row["tid"] = json!(tid);
            row["worker"] = json!(worker);
            row["scope"] = json!("thread");
            row["clock"] = json!("CLOCK_MONOTONIC");
            row["clock_origin_ns"] = json!(self.clock.0);
            row["alignment_uncertainty_ns"] = json!(self.clock.1);
            if let Some(cpu) = row["cpu"].as_u64() {
                row["processor_at_arm"] = self.processors[format!("cpu{cpu}")].clone();
            }
            if let Some(sampling) = &self.sampling {
                sampling.describe(&mut row);
            } else {
                row["requested_period_ns"] = json!(self.period);
            }
            if let Some(gap) = row["gap"].as_str() {
                source.reject(gap);
                // A malformed record or unusable sample lacks a stack. A
                // final scheduling gap alone cannot prove any sample fell
                // in the unscheduled interval.
                if row["name"] == "perf_summary" {
                    row["loss_unknown"] = json!(true);
                } else {
                    row["lost"] = json!(true);
                }
            }
            if let Some(pending) = pending {
                source.enqueue(pending, row, at);
            } else {
                source.publish(row, at, emit);
            }
        };
        let mut current = None;
        if let Err(e) = task.read(self.root.pid, self.clock.0, |mut row, allowed| {
            if allowed
                && row["kind"] == "sample"
                && *current.get_or_insert_with(|| source.symbols.current())
            {
                source.symbols.sampled(&mut row);
            }
            publish(source, row, pending.as_mut());
        }) {
            task.can_resolve = false;
            publish(
                source,
                json!({"kind":"event","name":"perf_gap","gap":e.to_string(),"time_ns":at,"uncertain_after_ns":task.trace.interrupt()}),
                pending.as_mut(),
            );
        }
        if let Some(pending) = pending.as_mut() {
            source.flush(pending, at);
        }
        if !close {
            return;
        }
        let mut row = json!({"kind":"event","name":"perf_summary","time_ns":at,"samples":task.trace.samples,
            "unattributed_samples":task.trace.unattributed,
            "switches":task.trace.switches,"inline_lost":task.trace.lost,"unclosed_switch_ns":task.trace.interrupt(),
            "provider":"perf_event_open","event":"PERF_COUNT_SW_TASK_CLOCK","privilege_filter":"user samples",
            "group":"independent","scaled":false});
        match task.ring.counts() {
            Ok((raw, enabled, running, lost)) => {
                row["raw_ns"] = json!(raw);
                row["enabled_ns"] = json!(enabled);
                row["running_ns"] = json!(running);
                row["final_lost"] = json!(lost);
                if lost.is_some_and(|n| n != task.trace.lost) {
                    row["gap"] = json!("perf final and inline loss counts differ");
                } else if running < enabled {
                    row["gap"] = json!("perf not scheduled throughout enabled interval");
                }
            }
            Err(e) => row["gap"] = json!(format!("missing perf counts: {e}")),
        }
        publish(source, row, None);
    }

    fn workers(&self, source: &mut Source) -> Result<BTreeMap<u32, u64>> {
        self.root.verify(&sample(self.root.pid)?.instance)?;
        let mut workers = BTreeMap::new();
        for entry in fs::read_dir(format!("/proc/{}/task", self.root.pid))? {
            let entry = entry?;
            let tid: u32 = entry
                .file_name()
                .to_str()
                .context("invalid task id")?
                .parse()?;
            if workers.len() >= 4096 {
                source.reject("perf task enumeration truncated at 4096");
                break;
            }
            match stat_path(&entry.path().join("stat")) {
                Ok(fields) => {
                    workers.insert(tid, fields.birth);
                }
                Err(error)
                    if error.downcast_ref::<std::io::Error>().is_some_and(|e| {
                        matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH))
                    }) => {} // Exited between readdir and stat.
                Err(error) => source.reject(format!("unavailable perf task {tid}: {error}")),
            }
        }
        ensure!(!workers.is_empty(), "no accessible perf tasks");
        Ok(workers)
    }

    pub fn poll(
        &mut self,
        sources: &mut [Source],
        at: u64,
        batch: &mut Option<&mut EmitBatch>,
        emit: &mut Emit,
        close: bool,
    ) {
        let source = &mut sources[self.source];
        if !source.enabled {
            return;
        }
        let mut workers = if close {
            BTreeMap::new()
        } else {
            match self.workers(source) {
                Ok(workers) => workers,
                Err(e) => {
                    source.reject(e);
                    BTreeMap::new()
                }
            }
        };
        for (tid, mut task) in std::mem::take(&mut self.tasks) {
            let same = workers.get(&tid) == Some(&task.birth);
            self.observe(&mut task, !same, source, at, batch, emit);
            if same {
                workers.remove(&tid);
                self.tasks.insert(tid, task);
            }
        }
        // Retain the existing subset first, even when other tasks are
        // denied or the process has grown beyond the descriptor budget.
        for (tid, birth) in workers {
            if self.tasks.len() == 64 {
                source.reject("perf limited to 64 concurrently observed threads");
                break;
            }
            match Task::open(&self.root, tid, birth, self.period, self.sampling.as_ref()) {
                Ok(task) => {
                    self.tasks.insert(tid, task);
                }
                Err(e) => source.reject(e),
            }
        }
        if self.tasks.is_empty() {
            source.enabled = false;
        }
    }
}
