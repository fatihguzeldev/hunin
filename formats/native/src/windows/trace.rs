//! Associate events within this ETL only. Neither a TID nor a virtual
//! address is an identity outside its observed lifetime.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn n(row: &Value, key: &str) -> u64 {
    row[key].as_u64().unwrap()
}

#[derive(Default)]
struct Lifetime(BTreeMap<u64, Option<usize>>);
impl Lifetime {
    fn record(&mut self, index: usize, event: &Value) {
        let start = matches!(n(event, "opcode"), 1 | 3 | 10);
        self.0
            .entry(n(event, "qpc"))
            .and_modify(|value| *value = None)
            .or_insert(start.then_some(index));
    }
    fn at(&self, t: u64) -> Option<usize> {
        let (&begin, &idx) = self.0.range(..=t).next_back()?;
        if begin == t { None } else { idx }
    }
}

#[derive(Default)]
struct Join {
    processes: BTreeMap<u64, Lifetime>,
    threads: BTreeMap<u64, Lifetime>,
    images: BTreeMap<u64, BTreeMap<u64, Lifetime>>,
    walks: BTreeMap<(u64, u64), Vec<usize>>,
    samples: BTreeMap<(u64, u64), usize>,
}

impl Join {
    fn index(rows: &[Value]) -> Self {
        let mut index = Self::default();
        for (i, r) in rows.iter().enumerate() {
            match r["kind"].as_str().unwrap() {
                "windows.etw.process" => {
                    index.processes.entry(n(r, "pid")).or_default().record(i, r)
                }
                "windows.etw.thread" => index.threads.entry(n(r, "tid")).or_default().record(i, r),
                "windows.etw.image" => index
                    .images
                    .entry(n(r, "pid"))
                    .or_default()
                    .entry(n(r, "base"))
                    .or_default()
                    .record(i, r),
                "windows.etw.stack" => index
                    .walks
                    .entry((n(r, "event_qpc"), n(r, "tid")))
                    .or_default()
                    .push(i),
                "windows.etw.sample" => {
                    *index.samples.entry((n(r, "qpc"), n(r, "tid"))).or_default() += 1
                }
                _ => (),
            }
        }
        index
    }

    fn worker(&self, rows: &[Value], tid: u64, t: u64) -> Option<Worker> {
        let thread = self.threads.get(&tid)?.at(t)?;
        let pid = n(&rows[thread], "pid");
        let process = self.processes.get(&pid)?.at(t)?;
        if tid == 0 || n(&rows[process], "qpc") > n(&rows[thread], "qpc") {
            return None;
        }
        Some(Worker {
            thread,
            process,
            pid,
        })
    }

    fn image(&self, rows: &[Value], worker: Worker, pc: u64, t: u64) -> Option<usize> {
        let (_, lifetime) = self.images.get(&worker.pid)?.range(..=pc).next_back()?;
        let i = lifetime.at(t)?;
        let image = &rows[i];
        (n(image, "qpc") >= n(&rows[worker.process], "qpc")
            && pc - n(image, "base") < n(image, "size"))
        .then_some(i)
    }

    fn stack(
        &self,
        rows: &[Value],
        sample: &Value,
        worker: Worker,
    ) -> Result<(Vec<Value>, Vec<usize>)> {
        let (t, tid) = (n(sample, "qpc"), n(sample, "tid"));
        let key = (t, tid);
        ensure!(self.samples[&key] == 1, "duplicate sample key");
        let matches = self.walks.get(&key).context("no stack walk")?;
        ensure!(matches.len() <= 2, "ambiguous stack walks");
        let mut walks = Vec::new();
        let mut through = t;
        for &index in matches {
            let row = &rows[index];
            let at = n(row, "qpc");
            ensure!(
                at >= t
                    && n(row, "pid") == worker.pid
                    && self.worker(rows, tid, at) == Some(worker),
                "process or thread lifetime changed"
            );
            ensure!(
                row["pointer_width"] == sample["pointer_width"],
                "stack width mismatch"
            );
            through = through.max(at);
            walks.push(row["addresses_leaf_first"].as_array().unwrap());
        }
        if walks.len() == 2 {
            if walks[1][0] == sample["address"] {
                walks.swap(0, 1)
            }
            ensure!(
                sample["pointer_width"] == 8
                    && walks[0].len() + walks[1].len() <= 192
                    && walks[0]
                        .iter()
                        .all(|v| v.as_u64().unwrap() >= 0xffff_8000_0000_0000)
                    && walks[1]
                        .iter()
                        .all(|v| (0x1_0000..=0x7fff_ffff_ffff).contains(&v.as_u64().unwrap())),
                "ambiguous stack walks"
            );
        }
        ensure!(walks[0][0] == sample["address"], "stack leaf mismatch");
        let mut frames = Vec::new();
        for pc in walks
            .into_iter()
            .flatten()
            .rev()
            .map(|a| a.as_u64().unwrap())
        {
            let mapping = self.image(rows, worker, pc, t);
            ensure!(
                mapping == self.image(rows, worker, pc, through),
                "image lifetime changed"
            );
            let mut frame =
                json!({"id":[worker.process,pc],"address":pc,"resolution":"unresolved"});
            if let Some(i) = mapping {
                let image = &rows[i];
                let base = n(image, "base");
                frame["mapping"] = json!(base);
                frame["generation"] = json!(i);
                frame["offset"] = json!(pc - base);
                frame["module"] = image["path"].clone();
                frame["build"] = image["pe"]["build"].clone();
                frame["architecture"] = image["pe"]["architecture"].clone();
            }
            frames.push(frame);
        }
        Ok((frames, matches.clone()))
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
struct Worker {
    thread: usize,
    process: usize,
    pid: u64,
}

fn snapshot(rows: &mut [Value], index: &Join, binding: &Value) -> Option<usize> {
    let pid = binding["root"]["pid"].as_u64()?;
    let owner = index.processes.get(&pid)?;
    let snapshot = &binding["snapshot"];
    let (start, end) = (snapshot["start"].as_u64()?, snapshot["end"].as_u64()?);
    let process = owner.at(end)?;
    let Some(images) = index.images.get(&pid) else {
        return Some(process);
    };
    if start > end || owner.at(start) != Some(process) {
        return Some(process);
    }
    for image in snapshot["images"].as_array().into_iter().flatten() {
        let Some(history) = image["base"].as_u64().and_then(|base| images.get(&base)) else {
            continue;
        };
        let Some(i) = history.at(start) else { continue };
        if history.at(end) == Some(i)
            && n(&rows[i], "qpc") >= n(&rows[process], "qpc")
            && rows[i]["size"] == image["size"]
            && rows[i]["time_date_stamp"] == image["pe"]["time_date_stamp"]
        {
            rows[i]["pe"] = image["pe"].clone();
        }
    }
    Some(process)
}

pub(super) fn ns(qpc: u64, freq: u64) -> Option<u64> {
    (u128::from(qpc) * 1_000_000_000 / u128::from(freq))
        .try_into()
        .ok()
}

#[derive(Default)]
struct Scheduler {
    ready: BTreeMap<usize, Option<u64>>,
    running: BTreeMap<u64, (usize, u64)>,
    assigned: BTreeMap<usize, u64>,
    stopped: BTreeMap<usize, (u64, u64)>,
    gaps: u64,
}

impl Scheduler {
    fn observe(&mut self, row: &mut Value, worker: Option<Worker>, old: Option<Worker>, freq: u64) {
        let t = n(row, "qpc");
        if row["name"] == "ReadyThread" {
            if let Some(w) = worker {
                self.ready
                    .entry(w.thread)
                    .and_modify(|v| *v = None)
                    .or_insert(Some(t));
            }
            return;
        }
        let cpu = n(row, "cpu");
        if let Some((thread, begin)) = self.running.remove(&cpu) {
            self.assigned.remove(&thread);
            if old.is_some_and(|w| w.thread == thread) && t > begin {
                row["previous_running_ns"] = json!(ns(t - begin, freq));
                row["previous_switch_qpc"] = json!(begin);
            } else {
                self.ready.remove(&thread);
                row["scheduling_gap"] =
                    json!("switch time or outgoing thread conflicts with previous switch");
                row["uncertain_after_qpc"] = json!(begin);
            }
        }
        if let Some(w) = old {
            self.ready.remove(&w.thread);
            if let Some(other) = self.assigned.remove(&w.thread) {
                self.running.remove(&other);
                row["scheduling_gap"] =
                    json!("outgoing thread was last observed on another processor");
            }
            self.stopped.insert(w.thread, (cpu, t));
        }
        if let Some(w) = worker {
            if let Some(other) = self.assigned.insert(w.thread, cpu) {
                self.running.remove(&other);
                self.ready.remove(&w.thread);
                row["scheduling_gap"] = json!("incoming thread lacks an intervening switch out");
            }
            self.running.insert(cpu, (w.thread, t));
            if let Some((last_cpu, left)) = self.stopped.remove(&w.thread)
                && left < t
                && row.get("scheduling_gap").is_none()
            {
                row["switch_out_cpu"] = json!(last_cpu);
                row["switch_out_qpc"] = json!(left);
                row["migrated"] = json!(last_cpu != cpu);
                row["off_cpu_ns"] = json!(ns(t - left, freq));
            }
            if let Some(candidate) = self.ready.remove(&w.thread) {
                if let Some(ready) = candidate
                    && t > ready
                    && row.get("scheduling_gap").is_none()
                {
                    row["ready_to_run_ns"] = json!(ns(t - ready, freq));
                    row["ready_qpc"] = json!(ready);
                } else {
                    row["ready_uncertain"] =
                        json!("ambiguous or tied ready event, or interrupted switch sequence");
                }
            }
        }
        if row.get("scheduling_gap").is_some() {
            self.gaps += 1;
        }
    }
}

pub(super) fn project(
    mut rows: Vec<Value>,
    mut report: Value,
    binding: &Value,
) -> Result<Vec<Value>> {
    let freq = report["qpc_frequency"]
        .as_u64()
        .filter(|&n| n > 0)
        .context("missing QPC frequency")?;
    let lost = binding["stop_metadata_unavailable"] == true
        || report["events_lost"] != 0
        || report["buffers_lost"] != 0
        || report["malformed"] != 0
        || report["finalized"] != true
        || !report["read_error"].is_null()
        || ["events_lost", "buffers_lost"]
            .iter()
            .any(|&k| binding[k].as_u64().unwrap_or(0) > 0);
    let io_lost = lost || report["malformed_io"].as_u64().unwrap_or(0) > 0;
    report["lost"] = json!(io_lost);
    if let Some(meta) = binding.as_object() {
        report["bindings"] = Value::Object(
            meta.iter()
                .filter(|(k, _)| k.as_str() != "pdb_data")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        );
    }
    let trace = binding["session"]
        .as_str()
        .or_else(|| report["trace_id"].as_str())
        .unwrap_or("unknown");
    rows.sort_by_key(|r| n(r, "qpc"));
    let index = Join::index(&rows);
    let root = if lost {
        None
    } else {
        snapshot(&mut rows, &index, binding)
    };
    let mut scheduler = Scheduler::default();
    let mut operations = super::io::Operations::default();
    let mut budget = 96usize << 20;
    let mut joined = 0;
    for i in 0..rows.len() {
        let mut row = std::mem::take(&mut rows[i]);
        row["record_index"] = json!(i);
        let t = n(&row, "qpc");
        if let Some(host_ns) = ns(t, freq) {
            row["source_ns"] = json!(host_ns);
            if let Some(zero) = binding["anchor"][0].as_u64() {
                if let Some(time) = host_ns.checked_sub(zero) {
                    row["time_ns"] = json!(time);
                    row["alignment_uncertainty_ns"] = binding["anchor"][1].clone();
                    if binding["duration_ns"].as_u64().is_some_and(|d| time > d) {
                        row["outside_recording"] = json!(true)
                    }
                } else {
                    row["outside_recording"] = json!(true)
                }
            }
        }
        let kind = row["kind"].as_str().unwrap();
        let sample = kind == "windows.etw.sample";
        let io = matches!(
            kind,
            "windows.etw.file" | "windows.etw.disk" | "windows.etw.network"
        );
        let scheduling = matches!(kind, "windows.etw.switch" | "windows.etw.ready");
        if let Some(interval) = row["response_qpc"].as_u64() {
            row["response_ns"] = json!(ns(interval, freq));
        }
        if sample || io || scheduling {
            let identify = |key: &str| {
                if lost || row["phase"] == "complete" {
                    None
                } else {
                    row[key]
                        .as_u64()
                        .and_then(|tid| index.worker(&rows, tid, t))
                }
            };
            let (worker, old) = (identify("tid"), identify("old_tid"));
            if let Some(w) = worker {
                row["pid"] = json!(w.pid);
                row["worker"] = json!(format!("etw:{trace}:{}:{}", n(&row, "tid"), w.thread));
            }
            if !lost
                && let Some(pid) = row["pid"].as_u64()
                && let Some(process) = index.processes.get(&pid).and_then(|life| life.at(t))
            {
                row["process_record"] = json!(process);
                row["target"] = if root == Some(process) {
                    binding["root"]["target"].clone()
                } else {
                    json!(format!("etw:{trace}:{pid}:{process}"))
                };
            }
            if io {
                if !io_lost {
                    operations.link(&rows, i, &mut row, freq)
                }
            } else if sample {
                let matched = worker
                    .context("lifetime unavailable")
                    .and_then(|w| index.stack(&rows, &row, w));
                match matched {
                    Ok((frames, walks)) => {
                        row["stack"] = Value::Array(frames);
                        row["stack_records"] = json!(walks);
                        joined += 1;
                    }
                    Err(e) => {
                        row["stack"] = json!([]);
                        row["unmatched"] = json!(e.to_string());
                    }
                }
            } else {
                if let Some(w) = old {
                    row["old_pid"] = json!(w.pid);
                    row["old_worker"] =
                        json!(format!("etw:{trace}:{}:{}", n(&row, "old_tid"), w.thread));
                }
                if lost {
                    row["scheduling_gap"] = json!("trace loss or incomplete finalization");
                } else {
                    scheduler.observe(&mut row, worker, old, freq);
                }
            }
        }
        budget = budget
            .checked_sub(serde_json::to_vec(&row)?.len())
            .context("ETL expansion exceeds limit")?;
        rows[i] = row;
    }
    report["joined_samples"] = json!(joined);
    report["scheduling_conflicts"] = json!(scheduler.gaps);
    if scheduler.gaps != 0 {
        report["lost"] = json!(true);
    }
    if binding["pdb_inputs"]
        .as_array()
        .is_some_and(|v| !v.is_empty())
    {
        report["symbols"] = super::symbols::resolve(&mut rows, binding);
    }
    report["events"] = json!(rows.len());
    super::pmc::project(&mut rows, &mut report, &binding["pmc"], budget)?;
    rows.insert(0, report);
    Ok(rows)
}
