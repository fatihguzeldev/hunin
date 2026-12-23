use crate::sources::{Output, gpu, provider};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::Read,
    path::Path,
};

const STREAM_LIMIT: u64 = 16 << 20;

pub(crate) type Emit<'a> = dyn FnMut(&str, Value) -> Result<()> + 'a;
/// An error means no member of the delivery was committed.
pub type EmitBatch<'a> = dyn FnMut(&str, &[Value]) -> Result<()> + 'a;
pub(crate) struct Pending<'a, 'b> {
    deliver: &'a mut EmitBatch<'b>,
    rows: Vec<Value>,
}
impl<'a, 'b> Pending<'a, 'b> {
    pub(crate) fn new(deliver: &'a mut EmitBatch<'b>) -> Self {
        Self {
            deliver,
            rows: Vec::new(),
        }
    }
}

pub(crate) struct Source {
    pub id: String,
    pub clock_origin: Option<(u64, u64)>,
    offer: Value,
    pub enabled: bool,
    file: Option<File>,
    gpu: Option<gpu::Delivery>,
    task_hooks: Option<crate::sources::javascript::TaskHooks>,
    // Save only bytes read through the original descriptor, including invalid records.
    pub original_stream: Option<Vec<u8>>,
    promised_events: Option<u64>,
    buf: Vec<u8>,
    remaining: u64,
    accepted: u64,
    failed: u64,
    pub last: Option<u64>,
    first: Option<u64>,
    reason: Option<String>,
    open: BTreeSet<String>,
    seen: BTreeSet<String>,
    sequence: BTreeMap<String, u64>,
    missing_sequence_numbers: u64,
    rejected_boundaries: Vec<Value>,
    overflow: bool,
    #[cfg(target_os = "linux")]
    pub symbols: crate::platforms::images::ImageSymbols,
    completed: bool,
    values: BTreeMap<String, Value>,
    pub outputs: crate::bindings::checks::Outputs,
    gaps: Vec<Value>,
    omitted_gaps: u64,
    missed: u64,
    unscheduled: BTreeSet<u64>,
}
pub(crate) fn original(path: &Path, max: u64) -> Result<(Vec<u8>, bool)> {
    ensure!(path.symlink_metadata()?.is_file(), "non-regular output");
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut data = vec![];
    options.open(path)?.take(max + 1).read_to_end(&mut data)?;
    let truncated = data.len() as u64 > max;
    data.truncate(max as usize);
    Ok((data, truncated))
}
impl Source {
    pub fn start(offer: &Value, dir: &Path) -> Result<Self> {
        let id = offer["id"].as_str().context("missing source")?.to_string();
        let enabled = offer["available"] == true;
        let file = if enabled && let Some(Output::Stream(name)) = provider(&id).map(|p| p.output) {
            Some(
                OpenOptions::new()
                    .create_new(true)
                    .read(true)
                    .write(true)
                    .open(dir.join(name))?,
            )
        } else {
            None
        };
        Ok(Self {
            original_stream: (file.is_some() && id != "sdk").then(Vec::new),
            promised_events: None,
            id,
            clock_origin: None,
            enabled,
            offer: offer.clone(),
            file,
            gpu: gpu::Delivery::new(offer),
            task_hooks: (enabled && offer["id"] == "node.tasks").then(Default::default),
            buf: vec![],
            remaining: STREAM_LIMIT,
            accepted: 0,
            failed: 0,
            last: None,
            first: None,
            reason: None,
            open: BTreeSet::new(),
            seen: BTreeSet::new(),
            sequence: BTreeMap::new(),
            missing_sequence_numbers: 0,
            rejected_boundaries: vec![],
            overflow: false,
            #[cfg(target_os = "linux")]
            symbols: Default::default(),
            completed: false,
            values: BTreeMap::new(),
            outputs: Default::default(),
            gaps: vec![],
            omitted_gaps: 0,
            missed: 0,
            unscheduled: BTreeSet::new(),
        })
    }
    pub fn remove(&mut self, at: u64) -> Value {
        self.enabled = false;
        self.offer["removed_ns"] = json!(at);
        self.reason
            .get_or_insert_with(|| "source removed before recording ended".into());
        self.offer["generation"].clone()
    }
    pub fn optional(&self) -> bool {
        self.offer["required"] == false
    }
    pub fn ready(&mut self, at: u64) {
        self.offer["ready_ns"] = json!(at);
    }
    pub fn decline(&mut self, reason: &str) {
        self.enabled = false;
        self.file = None;
        self.original_stream = None;
        self.offer["available"] = json!(false);
        self.offer["reason"] = json!(reason);
        self.offer["unavailable_at"] = json!("preparation");
    }
    pub fn periodic(&self) -> bool {
        self.offer["delivery"] == "periodic"
    }
    pub fn failed_required(&self) -> bool {
        self.offer["required"] == true && self.failed > 0
    }
    pub fn reject(&mut self, error: impl ToString) {
        self.failed += 1;
        self.reason.get_or_insert_with(|| error.to_string());
    }
    pub fn sampling_tick(&mut self, scheduled: u64, current: u64, period: u64) {
        let previous = self.offer["last_sampling_tick_ns"]
            .as_u64()
            .or_else(|| self.offer["joined_ns"].as_u64())
            .unwrap_or(scheduled);
        if self.offer["first_sampling_tick_ns"].is_null() {
            self.offer["first_sampling_tick_ns"] = json!(current);
        }
        self.offer["last_sampling_tick_ns"] = json!(current);
        self.offer["sampling_period_ns"] = json!(period);
        self.gap(previous, current, period);
    }
    pub fn close_sampling(&mut self, alive: u64, stop: u64) {
        if !self.enabled && self.offer["removed_ns"].is_null() {
            return;
        }
        let (Some(last), Some(period)) = (
            self.offer["last_sampling_tick_ns"].as_u64(),
            self.offer["sampling_period_ns"].as_u64(),
        ) else {
            return;
        };
        let end = self.offer["removed_ns"].as_u64().unwrap_or(stop).min(stop);
        let confirmed = alive.min(end);
        let prior = self.missed;
        self.gap(last, confirmed, period);
        // A child reaped after a blocking write may have exited at any
        // point since the last liveness check. Never charge it that time.
        let possible = (end.saturating_sub(last) / period).saturating_sub(1);
        self.offer["terminal_sampling"] = json!({
            "after_ns":last, "observed_end_ns":end.max(last), "past_deadline_ns":last.saturating_sub(end),
            "last_confirmed_alive_ns":confirmed, "missed":self.missed-prior,
            "additional_misses_unknown":possible > self.missed-prior,
        });
    }
    fn gap(&mut self, previous: u64, current: u64, period: u64) {
        let missed = current.saturating_sub(previous) / period;
        if missed >= 2 {
            self.missed += missed - 1;
            if self.gaps.len() == 256 {
                self.gaps.pop();
                self.omitted_gaps += 1;
            }
            self.gaps
                .push(json!({"after_ns":previous,"before_ns":current,"missed":missed-1}));
            self.reason.get_or_insert_with(|| "sampling gap".into());
        }
    }
    pub fn publish_snapshots(
        &mut self,
        rows: impl IntoIterator<Item = Value>,
        before: u64,
        at: u64,
        batch: &mut Option<&mut EmitBatch>,
        emit: &mut Emit,
    ) {
        let mut pending = batch.as_deref_mut().map(Pending::new);
        for mut row in rows {
            self.snapshot(&mut row, before, at);
            if let Some(pending) = pending.as_mut() {
                self.enqueue(pending, row, at);
            } else {
                self.publish(row, at, emit);
            }
        }
        if let Some(pending) = pending.as_mut() {
            self.flush(pending, at);
        }
    }
    fn snapshot(&mut self, row: &mut Value, before: u64, at: u64) {
        if self.id == "hardware"
            && let Some(id) = row["kernel_event_id"].as_u64()
        {
            // A group opened on a sleeping target may have no running time
            // until after release. Require evidence of scheduling by close.
            if row["name"] == "counter_unscheduled" {
                self.unscheduled.insert(id);
            } else if row["running_ns"].as_u64().is_some_and(|n| n > 0) {
                self.unscheduled.remove(&id);
            }
            if row["reset"] == true {
                self.reject("hardware count or scheduling clock discontinuity");
            }
        }
        // The OS can observe each field at any point during the read.
        row["read_start_ns"] = json!(before);
        row["time_ns"] = json!(at);
        row["time_bounds"] = json!([before, at]);
    }
    pub fn publish(&mut self, row: Value, at: u64, emit: &mut Emit) {
        if let Err(error) = self.try_publish(row, at, emit) {
            self.reject(error);
        }
    }
    fn annotate(&self, row: &mut Value) {
        if let Some(generation) = self.offer.get("generation") {
            row["source_generation"] = generation.clone();
        }
        if self.periodic() {
            if let Some(period) = self.offer.get("sampling_period_ns") {
                row["sampling_period_ns"] = period.clone();
            }
            row["sampling_missed_intervals"] = json!(self.missed);
            if let Some(gap) = self.gaps.last() {
                row["sampling_last_gap"] = gap.clone();
            }
        }
    }
    pub fn try_publish(&mut self, mut row: Value, at: u64, emit: &mut Emit) -> Result<()> {
        self.annotate(&mut row);
        emit(&self.id, row)?;
        self.accepted += 1;
        self.first.get_or_insert(at);
        self.last = Some(at);
        Ok(())
    }
    pub(crate) fn enqueue(&mut self, pending: &mut Pending, mut row: Value, at: u64) {
        self.annotate(&mut row);
        pending.rows.push(row);
        if pending.rows.len() >= 128 {
            self.flush(pending, at);
        }
    }
    pub(crate) fn flush(&mut self, pending: &mut Pending, at: u64) {
        let count = pending.rows.len() as u64;
        if count == 0 {
            return;
        }
        match (pending.deliver)(&self.id, &pending.rows) {
            Ok(()) => {
                self.accepted += count;
                self.first.get_or_insert(at);
                self.last = Some(at);
            }
            Err(e) => {
                self.failed += count - 1;
                self.reject(e);
            }
        }
        pending.rows.clear();
    }
    fn event(
        &mut self,
        line: &[u8],
        pid: u32,
        target: &str,
        now: u64,
        pending: Option<&mut Pending>,
        emit: &mut Emit,
    ) -> Result<()> {
        let mut row: Value = serde_json::from_slice(line)?;
        #[cfg(target_os = "linux")]
        if self.id == "linux.calls" {
            self.symbols.instrumented(&mut row);
        } else if self.id == "linux.wall" {
            if let Some(fields) = row.as_array() {
                row = self.symbols.wall_sample(fields)?;
            } else {
                ensure!(
                    row["name"] == "wall_end" && row["samples"] == self.accepted,
                    "unmatched native sample summary"
                );
            }
        }
        ensure!(row.is_object() && row["pid"] == pid, "unbound producer PID");
        ensure!(
            row.get("artifact").is_none()
                && !row.as_object().unwrap().keys().any(|k| k.starts_with('_'))
                && row.get("source_generation").is_none()
                && row.get("target").is_none()
                && row.get("time_ns").is_none(),
            "reserved event field"
        );
        if self.id == "sdk" {
            crate::bindings::observation::validate(&mut row)?;
        }
        let name = row["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("missing name")?
            .to_owned();
        // Worker isolates and browser documents have independent writers.
        // Their sequence 1 and operation IDs may legitimately be identical.
        let producer = match row.get("producer") {
            Some(value) => {
                ensure!(
                    value.is_u64() || value.as_str().is_some_and(|s| !s.is_empty()),
                    "invalid producer"
                );
                value.clone()
            }
            None if row["scope"] == "browser_document" => {
                ensure!(
                    row["context"].as_str().is_some_and(|s| !s.is_empty()),
                    "invalid document"
                );
                row["context"].clone()
            }
            None => Value::Null,
        };
        let producer_key = producer.to_string();
        let previous = self.sequence.get(&producer_key).copied().unwrap_or(0);
        let sequence = row
            .get("sequence")
            .map(|seq| seq.as_u64().context("invalid producer sequence"))
            .transpose()?;
        if let Some(seq) = sequence {
            ensure!(seq > previous, "duplicate or out of order sequence");
        }
        if let Some(local) = row
            .get("event_id")
            .cloned()
            .or_else(|| sequence.map(Value::from))
        {
            ensure!(
                local.is_u64() || local.as_str().is_some_and(|s| !s.is_empty()),
                "invalid event identity"
            );
            // Keep the local ID as reported. Encoding (producer, ID) as
            // text here aliases an anonymous writer's literal string ID.
            row["event_id"] = local;
        }
        let kind = row["kind"].as_str().context("missing event kind")?;
        let operation = match kind {
            "start" | "end" => {
                let id = row["operation"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("missing operation ID")?;
                let key = json!([producer, row["context"], row["task"], id]).to_string();
                if self.open.contains(&key) == (kind == "start") {
                    let reason = if kind == "start" {
                        "duplicate operation start"
                    } else {
                        "unmatched operation end"
                    };
                    if self.rejected_boundaries.len() < 32 {
                        self.rejected_boundaries.push(json!({"reason":reason,"operation":id,"name":name,
                            "producer":producer,"context":row["context"],"task":row["task"],"sequence":sequence}));
                    }
                    anyhow::bail!(reason);
                }
                Some((key, kind == "start"))
            }
            "value" | "metric" | "increment" | "total" | "gauge" => {
                ensure!(
                    row["value"].is_number() && row["unit"].as_str().is_some_and(|s| !s.is_empty()),
                    "invalid numeric report"
                );
                None
            }
            "custom" => {
                ensure!(row["value"].is_object(), "invalid custom fields");
                None
            }
            "gpu.activity" | "gpu.metric" | "gpu.resource" if self.gpu.is_some() => None,
            "check" | "event" | "mark" | "sample" => None,
            _ => anyhow::bail!("unsupported event kind"),
        };
        if matches!(self.id.as_str(), "ruby.calls" | "python.calls") {
            if self.promised_events.is_none() {
                ensure!(kind == "total", "missing call summary");
                self.promised_events =
                    Some(row["events"].as_u64().context("missing call event count")?);
            } else {
                ensure!(
                    kind == "event" && sequence.is_some(),
                    "expected ordered call event"
                );
            }
        }
        if matches!(self.id.as_str(), "python.wall" | "ruby.wall") {
            ensure!(
                !self.completed && sequence.is_some() && row["source_ns"].is_u64(),
                "invalid wall sample"
            );
            if name == "wall_end" {
                ensure!(
                    kind == "event"
                        && row["samples"] == self.accepted
                        && (self.accepted > 0 || row["complete"] == false),
                    "wall sample count mismatch"
                );
            } else {
                let worker = match self.id.as_str() {
                    "ruby.wall" => row["worker"].as_u64(),
                    _ => row["worker"].as_str().and_then(|s| s.parse().ok()),
                };
                ensure!(
                    kind == "sample"
                        && name == "wall"
                        && worker.is_some_and(|id| id > 0)
                        && row["stack"]
                            .as_array()
                            .is_some_and(|frames| (1..=512).contains(&frames.len())),
                    "invalid thread stack"
                );
            }
        }
        if self.id == "pypy.jit" {
            ensure!(
                kind == "event"
                    && !self.completed
                    && sequence.is_some()
                    && row["source_ns"].is_u64(),
                "invalid PyPy JIT event"
            );
            match name.as_str() {
                "jit_compile" | "jit_abort" | "jit_trace_too_long" => {
                    let generation = (name == "jit_compile").then_some(&row["sequence"]);
                    ensure!(
                        row["worker"].as_u64().is_some_and(|w| w > 0)
                            && row.get("generation") == generation,
                        "invalid PyPy JIT notification identity"
                    );
                }
                "jit_end" => {
                    let total = ["jit_compile", "jit_abort", "jit_trace_too_long"]
                        .iter()
                        .try_fold(0_u64, |n, k| n.checked_add(row["counts"][k].as_u64()?));
                    ensure!(
                        row["events"] == self.accepted && total == Some(self.accepted),
                        "PyPy JIT notification count mismatch"
                    );
                    self.completed = row["complete"] == true;
                }
                _ => anyhow::bail!("unknown PyPy JIT notification"),
            }
        }
        if let Some(gpu) = &mut self.gpu {
            gpu.event(&row)?;
            row["program_sha256"] = self.offer["gpu"]["program_sha256"].clone();
            row["pass_count"] = self.offer["gpu"]["passes"].clone();
        }
        let mut inventory = None;
        if self.id == "node.memory" {
            ensure!(
                !self.completed
                    && row.get("producer").is_none()
                    && row["scope"] == "v8_main_isolate"
                    && sequence.is_some(),
                "invalid main isolate heap event"
            );
            if name == "heap_inventory" {
                ensure!(self.accepted == 0, "duplicate V8 heap inventory");
                inventory = Some(crate::sources::node_heap::inventory(&self.offer, &row)?);
            } else {
                ensure!(
                    self.offer.get("node_heap_inventory").is_some(),
                    "missing initial V8 heap inventory"
                );
            }
        }
        if let Some(id) = row.get("event_id") {
            ensure!(
                self.seen.insert(json!([producer, id]).to_string()),
                "duplicate event identity"
            )
        }
        if let Some(seq) = sequence {
            if seq != previous + 1 {
                self.missing_sequence_numbers = self
                    .missing_sequence_numbers
                    .saturating_add(seq - previous - 1);
                self.reject("producer sequence gap")
            }
            self.sequence.insert(producer_key, seq);
        }
        if let Some(hooks) = &mut self.task_hooks {
            hooks.observe(&row)?;
        }
        if row["dropped"].as_u64().unwrap_or(0) > 0 {
            self.reject("producer dropped events")
        }
        let reference = self.outputs.reference(&row, self.accepted + 1);
        let value = row.get("value").cloned();
        row["target"] = json!(target);
        row["received_ns"] = json!(now);
        if matches!(
            row["name"].as_str(),
            Some("memory_end" | "calls_end" | "wall_end" | "timeline_end")
        ) && row["complete"] == true
        {
            self.completed = true;
        }
        if row["complete"] == false {
            self.reject("incomplete producer interval")
        }
        if matches!(
            self.id.as_str(),
            "python.wall"
                | "ruby.wall"
                | "ruby.calls"
                | "python.memory"
                | "python.calls"
                | "pypy.jit"
                | "linux.calls"
                | "linux.wall"
        ) && let Some((zero, uncertainty)) = self.clock_origin
            && let Some(stamp) = row["source_ns"]
                .as_u64()
                .and_then(|n| n.checked_sub(zero))
                .filter(|&t| t <= now + uncertainty)
        {
            row["time_ns"] = json!(stamp);
            row["clock"] = json!(if self.id.starts_with("linux.") {
                "CLOCK_MONOTONIC"
            } else if self.id.starts_with("ruby.") {
                "ruby.CLOCK_MONOTONIC"
            } else {
                "time.monotonic_ns"
            });
            row["clock_origin_ns"] = json!(zero);
            row["alignment_uncertainty_ns"] = json!(uncertainty);
        }
        // Only independent events can wait for a batch commit. Publish them
        // before an operation boundary or a result that depends on delivery.
        if let Some(pending) = pending {
            let independent = match self.id.as_str() {
                "python.memory" => {
                    matches!(row["kind"].as_str(), Some("sample" | "value" | "gauge"))
                }
                _ => row["kind"] == "event",
            };
            if independent {
                self.enqueue(pending, row, now);
                return Ok(());
            }
            self.flush(pending, now);
        }
        let before = self.accepted;
        self.publish(row, now, emit);
        if self.accepted != before {
            if let Some(inventory) = inventory {
                self.offer["node_heap_inventory"] = inventory;
            }
            if let Some((key, begin)) = operation {
                if begin {
                    self.open.insert(key);
                } else {
                    self.open.remove(&key);
                }
            }
            if let Some(v) = value {
                if let Some(reference) = reference {
                    self.outputs.accept(&name, v, reference);
                } else if self.id == "node.memory" {
                    self.values.insert(name, v);
                }
            }
        }
        Ok(())
    }
    pub fn drain(
        &mut self,
        pid: u32,
        target: &str,
        now: u64,
        finalizing: bool,
        batch: &mut Option<&mut EmitBatch>,
        emit: &mut Emit,
    ) {
        let Some(file) = self.file.as_ref() else {
            return;
        };
        // Trim only the file handle we created. Never reopen a path that
        // a target could have replaced with a symlink to another file.
        if file.metadata().is_ok_and(|m| m.len() > STREAM_LIMIT) {
            let result = file.set_len(STREAM_LIMIT);
            if !self.overflow {
                self.overflow = true;
                self.reject("stream byte limit");
            }
            if let Err(e) = result {
                self.reject(e);
                self.file = None;
                return;
            }
        }
        // CUPTI can deliver configuration events before acquiring the requested
        // counters. Keep an optional helper's data provisional until it arms.
        if !finalizing
            && self.gpu.is_some()
            && self.optional()
            && self.offer.get("ready_ns").is_none()
        {
            return;
        }
        if self.remaining == 0 && !finalizing {
            return;
        }
        let mut buf = std::mem::take(&mut self.buf);
        let pending = buf.len();
        let budget = if finalizing {
            self.remaining + 1
        } else {
            (self.remaining + 1).min(65536)
        };
        match self
            .file
            .as_mut()
            .unwrap()
            .take(budget)
            .read_to_end(&mut buf)
        {
            Err(e) => {
                self.reject(e);
                self.file = None;
                return;
            }
            Ok(n) if n as u64 > self.remaining => {
                if !self.overflow {
                    self.reject("stream byte limit")
                }
                self.overflow = true;
                self.remaining = 0;
                buf.pop();
            }
            Ok(n) => self.remaining -= n as u64,
        }
        #[cfg(target_os = "linux")]
        if buf.len() > pending {
            self.symbols.check_libraries();
        }
        if let Some(bytes) = &mut self.original_stream {
            bytes.extend_from_slice(&buf[pending..]);
        }
        let mut events = batch
            .as_deref_mut()
            .filter(|_| {
                matches!(
                    self.id.as_str(),
                    "node.tasks" | "deno.tasks" | "python.calls" | "ruby.calls" | "python.memory"
                )
            })
            .map(Pending::new);
        let mut start = 0;
        for (i, &byte) in buf.iter().enumerate().skip(pending) {
            if byte == b'\n' {
                if let Err(e) = self.event(&buf[start..i], pid, target, now, events.as_mut(), emit)
                {
                    self.reject(e)
                }
                start = i + 1;
            }
        }
        if let Some(events) = events.as_mut() {
            self.flush(events, now);
        }
        if finalizing && buf.len() != start {
            self.reject("incomplete last record")
        }
        self.buf = buf.split_off(start);
    }
    pub fn finish(
        mut self,
        dir: &Path,
        pid: u32,
        exited: bool,
        now: u64,
        emit: &mut Emit,
    ) -> Value {
        if self.enabled
            && let Some(Output::File(name, format)) = provider(&self.id).map(|p| p.output)
        {
            if !exited && self.id != "macos.sample" {
                self.offer["pending_exit_output"] = json!(true);
                self.reject("exit-only output pending, instrumentation may continue")
            } else if matches!(self.id.as_str(), "node.cpu" | "deno.cpu" | "bun.cpu") {
                let modules = self.offer.get("bun_scripts").cloned();
                crate::sources::javascript::profiles(
                    &self.id.clone(),
                    dir,
                    pid,
                    modules.as_ref(),
                    |result| match result {
                        Ok(row) => self.publish(row, now, emit),
                        Err(error) => self.reject(format!("{error:#}")),
                    },
                );
            } else {
                match original(&dir.join(name), 64 * 1024 * 1024) {
                    Ok((bytes, false)) if !bytes.is_empty() => {
                        let conversion = self.offer.get("conversion").cloned();
                        let raw_only = conversion.is_some() || matches!(format, "jfr" | "nettrace");
                        let row = json!({"artifact":{"format":format,"base64":STANDARD.encode(&bytes),"raw_only":raw_only}});
                        self.publish(row, now, emit);
                        for spec in conversion
                            .iter()
                            .chain(conversion.as_ref().and_then(|s| s.get("metadata")))
                        {
                            match crate::sources::convert(spec, &bytes) {
                                Ok(data) => {
                                    let mut artifact = json!({"format":spec["format"],"base64":STANDARD.encode(data)});
                                    if let Some(bindings) = spec.get("bindings") {
                                        artifact["bindings"] = bindings.clone();
                                    }
                                    self.publish(json!({"artifact":artifact}), now, emit);
                                }
                                Err(e) => self.reject(e),
                            }
                        }
                    }
                    Ok(_) => self.reject("empty or oversized profile"),
                    Err(e) => self.reject(e),
                }
            }
        }
        if let Some(bytes) = self.original_stream.take()
            && !bytes.is_empty()
            && let Err(error) = emit(
                &self.id,
                json!({"artifact":{"format":if self.overflow{"jsonl-prefix"}else{"jsonl"},"base64":STANDARD.encode(bytes),"raw_only":true}}),
            )
        {
            self.reject(error);
        }
        if self.enabled && self.gpu.as_ref().is_some_and(|gpu| !gpu.complete()) {
            self.reject("missing GPU pass summary");
        }
        if let Some(hooks) = &self.task_hooks
            && let Err(error) = hooks.finish(&mut self.offer)
        {
            self.reject(error);
        }
        if self.enabled
            && matches!(self.id.as_str(), "ruby.calls" | "python.calls")
            && self.promised_events != self.accepted.checked_sub(1)
        {
            self.reject("call trace disagrees with the final event count");
        }
        if self.id == "safari.timeline" && !self.completed {
            self.reject("missing or incomplete document timing snapshot");
        }
        if self.enabled && self.id == "pypy.jit" && !self.completed {
            self.reject("missing PyPy JIT interval summary");
        }
        if self.enabled
            && matches!(self.id.as_str(), "python.wall" | "ruby.wall")
            && !self.completed
        {
            self.reject("missing or incomplete wall sample summary");
        }
        if self.id == "linux.wall" && !self.completed {
            self.reject("missing or incomplete native sample summary");
        }
        if self.id == "linux.calls" && !self.completed {
            self.reject("missing instrumented call summary");
        }
        if self.enabled && self.id.ends_with(".memory") && !self.completed {
            self.reject("missing final allocation snapshot");
        }
        if self.enabled
            && self.id == "node.memory"
            && (self.offer["node_heap_inventory"].is_null()
                || self.offer["node_heap_fields"]
                    .as_array()
                    .is_none_or(|names| {
                        names.iter().any(|n| {
                            !n.as_str()
                                .is_some_and(|s| self.values.get(s).is_some_and(Value::is_number))
                        })
                    }))
        {
            self.reject("missing selected V8 heap readings or provider inventory");
        }
        if !self.unscheduled.is_empty() {
            self.offer["unscheduled_event_ids"] = json!(self.unscheduled);
            self.reject("no running time observed for requested hardware events");
        }
        if !self.open.is_empty() {
            self.reject("abandoned operations")
        }
        if self.accepted == 0 {
            self.reason.get_or_insert_with(|| "no delivery".into());
        }
        let status = if self.offer["available"] == false {
            "unavailable"
        } else if self.reason.is_none() {
            "complete"
        } else if self.offer["pending_exit_output"] == true {
            "partial"
        } else if self.accepted == 0 {
            "failed"
        } else {
            "partial"
        };
        let mut outcome = self.offer;
        if outcome["available"] == true {
            outcome["reason"] = json!(self.reason)
        }
        outcome["status"] = json!(status);
        outcome["observations"] = json!(self.accepted);
        outcome["rejected"] = json!(self.failed);
        outcome["first_delivery_ns"] = json!(self.first);
        outcome["last_delivery_ns"] = json!(self.last);
        outcome["coverage"] = json!(if self.missed > 0
            || self.failed > 0 && self.accepted > 0
            || outcome["removed_ns"].is_u64()
        {
            "partial"
        } else {
            "unknown"
        });
        outcome["gaps"] = json!(self.gaps);
        outcome["omitted_gaps"] = json!(self.omitted_gaps);
        outcome["missed_intervals"] = json!(self.missed);
        outcome["open_operations"] = json!(self.open);
        if self.missing_sequence_numbers > 0 || self.id == "sdk" {
            outcome["missing_sequence_numbers"] = json!(self.missing_sequence_numbers);
        }
        if self.id == "sdk" {
            outcome["stream_byte_limit"] = json!(STREAM_LIMIT);
            outcome["bytes_read"] = json!(STREAM_LIMIT - self.remaining);
            outcome["truncated"] = json!(self.overflow);
            outcome["rejected_boundary_examples"] = json!(self.rejected_boundaries);
            outcome["undelivered_tail"] = json!("unknown");
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source(dir: &Path) -> Source {
        Source::start(&json!({"available":true,"required":true,"id":"sdk"}), dir).unwrap()
    }
    #[test]
    fn latest_gap_advances_after_the_history_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut periodic = source(dir.path());
        periodic.offer["delivery"] = json!("periodic");
        for n in 0..=300 {
            periodic.sampling_tick(2 * n, 2 * n, 1);
        }
        assert_eq!(periodic.gaps.len(), 256);
        assert_eq!(periodic.omitted_gaps, 44);
        periodic.publish(json!({}), 601, &mut |_, row| {
            assert_eq!(row["sampling_last_gap"]["before_ns"], 600);
            assert_eq!(row["sampling_period_ns"], 1);
            assert_eq!(row["sampling_missed_intervals"], 300);
            Ok(())
        });
    }
    #[test]
    fn terminal_gaps_respect_liveness_and_generation_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let mut periodic = source(dir.path());
        periodic.offer["joined_ns"] = json!(400);
        periodic.sampling_tick(450, 450, 50);
        periodic.sampling_tick(500, 500, 50);
        periodic.close_sampling(650, 1100);
        assert_eq!(periodic.missed, 2);
        assert_eq!(periodic.gaps[0]["before_ns"], 650);
        assert_eq!(
            periodic.offer["terminal_sampling"]["additional_misses_unknown"],
            true
        );

        let delayed_dir = tempfile::tempdir().unwrap();
        let mut delayed = source(delayed_dir.path());
        delayed.sampling_tick(300, 450, 50);
        assert_eq!(delayed.missed, 2);
        assert_eq!(delayed.gaps[0]["after_ns"], 300);

        let removed_dir = tempfile::tempdir().unwrap();
        let mut removed = source(removed_dir.path());
        removed.sampling_tick(450, 450, 50);
        removed.remove(480);
        removed.close_sampling(650, 1100);
        assert_eq!(removed.missed, 0);
        assert_eq!(removed.offer["terminal_sampling"]["observed_end_ns"], 480);
        assert_eq!(
            removed.offer["terminal_sampling"]["additional_misses_unknown"],
            false
        );
    }
    #[test]
    fn independent_writers_and_failed_deliveries() {
        let dir = tempfile::tempdir().unwrap();
        let mut sdk = source(dir.path());
        let mut delivered = vec![];
        let mut emit = |_: &str, row: Value| {
            delivered.push((row["producer"].clone(), row["event_id"].clone()));
            Ok(())
        };
        for (kind, n) in [("start", 1), ("end", 2)] {
            for producer in ["a", "b"] {
                let event=json!({"pid":9,"producer":producer,"kind":kind,"operation":"same","name":"op","sequence":n}).to_string();
                sdk.event(event.as_bytes(), 9, "p", 10, None, &mut emit)
                    .unwrap();
                assert!(
                    sdk.event(event.as_bytes(), 9, "p", 10, None, &mut emit)
                        .is_err()
                );
            }
        }
        assert_eq!(delivered.len(), 4);
        assert_eq!(delivered[0], (json!("a"), json!(1)));
        assert_eq!(delivered[1], (json!("b"), json!(1)));
        assert!(sdk.open.is_empty());
        sdk.outputs = crate::bindings::checks::Outputs::declared(
            &json!({"checks":{"sdk":{"checksum":1777}}}),
        );
        let event = json!({"pid":9,"name":"checksum","kind":"value","value":1777,"unit":"count"});
        sdk.event(
            event.to_string().as_bytes(),
            9,
            "p",
            10,
            None,
            &mut |_, _| anyhow::bail!("storage full"),
        )
        .unwrap();
        assert_eq!(sdk.outputs.verdict("checksum", true)["accepted_values"], 0);
        assert_eq!(sdk.failed, 1);
    }
    #[test]
    fn managed_recordings_without_converters_are_retained_as_raw_bytes() {
        for (id, file) in [
            ("hotspot.jfr", "java.jfr"),
            ("coreclr.eventpipe", "clr.nettrace"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let source = Source::start(&json!({"available":true,"id":id}), dir.path()).unwrap();
            std::fs::write(dir.path().join(file), b"raw").unwrap();
            let summary = source.finish(dir.path(), 1, true, 11, &mut |_, row| {
                assert_eq!(row["artifact"]["raw_only"], true);
                assert_eq!(row["artifact"]["base64"], STANDARD.encode(b"raw"));
                Ok(())
            });
            assert_eq!(summary["status"], "complete");
        }
    }
    #[test]
    fn worker_cannot_replace_the_main_isolate_inventory() {
        let dir = tempfile::tempdir().unwrap();
        let offer =
            json!({"available":true,"id":"node.memory","node_heap_fields":["used_heap_size"]});
        let mut heap = Source::start(&offer, dir.path()).unwrap();
        let mut row = json!({"pid":9,"kind":"event","name":"heap_inventory","sequence":1,
            "scope":"v8_main_isolate","inventory":{"provider":"node:v8.getHeapStatistics",
            "node":"v22","v8":"12","executable":"node","selected":["used_heap_size"],
            "fields":[{"name":"used_heap_size","unit":"bytes","quantity":"gauge"}]}});
        heap.event(row.to_string().as_bytes(), 9, "p", 10, None, &mut |_, _| {
            Ok(())
        })
        .unwrap();
        row["inventory"]["v8"] = json!("replacement");
        row["producer"] = json!("worker");
        assert!(
            heap.event(
                row.to_string().as_bytes(),
                9,
                "p",
                11,
                None,
                &mut |_, _| panic!()
            )
            .is_err()
        );
        assert_eq!(heap.offer["node_heap_inventory"]["v8"], "12");
    }
    #[test]
    fn optional_gpu_preparation_is_provisional_until_armed() {
        let offer = json!({"available":true,"required":false,"id":"cuda.events",
            "gpu":{"passes":1,"metric_groups":[[]]}});
        for armed in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let mut gpu = Source::start(&offer, dir.path()).unwrap();
            std::fs::write(
                dir.path().join("cuda.jsonl"),
                b"{\"pid\":9,\"kind\":\"event\",\"name\":\"cupti_version\",\"pass\":0}\n",
            )
            .unwrap();
            gpu.drain(9, "p", 1, false, &mut None, &mut |_, _| panic!());
            if armed {
                gpu.ready(2);
                gpu.drain(9, "p", 3, false, &mut None, &mut |_, _| Ok(()));
                assert_eq!(gpu.accepted, 1);
            } else {
                gpu.decline("another CUPTI subscriber is active");
                gpu.drain(9, "p", 3, true, &mut None, &mut |_, _| panic!());
                let result = gpu.finish(dir.path(), 9, true, 4, &mut |_, _| panic!());
                assert_eq!(result["status"], "unavailable");
                assert_eq!(result["reason"], "another CUPTI subscriber is active");
                assert_eq!(result["observations"], 0);
                assert_eq!(result["rejected"], 0);
            }
        }
    }
    #[test]
    fn gpu_requires_every_pass_and_preserves_the_original_stream() {
        for (passes, expected) in [(1, "complete"), (2, "partial")] {
            let dir = tempfile::tempdir().unwrap();
            let offer = json!({"available":true,"id":"cuda.events","gpu":{"passes":passes,"metric_groups":vec![json!([]);passes]}});
            let mut gpu = Source::start(&offer, dir.path()).unwrap();
            let bytes = b"{\"pid\":9,\"kind\":\"value\",\"name\":\"cuda_interval\",\"unit\":\"ms\",\"value\":1,\"pass\":0}\n{\"pid\":9,\"kind\":\"event\",\"name\":\"gpu_pass_end\",\"pass\":0,\"complete\":true,\"checks\":{\"all_elements\":true}}\n";
            std::fs::write(dir.path().join("cuda.jsonl"), bytes).unwrap();
            gpu.drain(9, "p", 10, true, &mut None, &mut |_, _| Ok(()));
            std::fs::write(dir.path().join("cuda.jsonl"), b"replacement").unwrap();
            let mut original = None;
            let summary = gpu.finish(dir.path(), 1, true, 11, &mut |_, row| {
                original = Some(STANDARD.decode(row["artifact"]["base64"].as_str().unwrap())?);
                Ok(())
            });
            assert_eq!(summary["status"], expected);
            assert_eq!(original.unwrap(), bytes);
        }
    }

    #[test]
    fn oversized_stream_trims_only_the_original_handle() {
        let dir = tempfile::tempdir().unwrap();
        let mut sdk = source(dir.path());
        let file = sdk.file.as_ref().unwrap().try_clone().unwrap();
        file.set_len(STREAM_LIMIT + 4096).unwrap();
        sdk.drain(9, "p", 10, false, &mut None, &mut |_, _| panic!());
        assert_eq!(file.metadata().unwrap().len(), STREAM_LIMIT);
        assert!(sdk.overflow);
        assert_eq!(sdk.failed, 1);
    }

    #[test]
    fn memory_snapshot_is_published_before_the_completion_marker() {
        let dir = tempfile::tempdir().unwrap();
        let offer = json!({"available":true,"id":"python.memory","required":true});
        let mut source = Source::start(&offer, dir.path()).unwrap();
        let mut lines = String::new();
        for (kind, name) in [
            ("gauge", "traced_live"),
            ("value", "gc_duration"),
            ("sample", "live_allocations"),
            ("event", "memory_end"),
        ] {
            lines.push_str(
                &json!({"kind":kind,"name":name,"pid":9,"value":7,"unit":"bytes","complete":true})
                    .to_string(),
            );
            lines.push('\n');
        }
        std::fs::write(dir.path().join("python-memory.jsonl"), lines).unwrap();
        let saved = std::cell::Cell::new(false);
        source.drain(
            9,
            "instance",
            44,
            false,
            &mut Some(&mut |_, rows| {
                assert_eq!(rows.len(), 3);
                assert_eq!(rows[2]["name"], "live_allocations");
                saved.set(true);
                Ok(())
            }),
            &mut |_, row| {
                assert!(saved.get());
                assert_eq!(row["name"], "memory_end");
                Ok(())
            },
        );
        assert_eq!(source.accepted, 4);
        assert!(source.completed);
    }

    #[test]
    fn bad_task_metadata_cannot_reject_its_neighbors() {
        let dir = tempfile::tempdir().unwrap();
        let offer = json!({"available":true,"id":"deno.tasks","required":true});
        let mut source = Source::start(&offer, dir.path()).unwrap();
        let mut input = String::new();
        for extra in [
            json!({"event_id":1}),
            json!({"_delivery":"fake"}),
            json!({"event_id":null}),
            json!({"event_id":2}),
        ] {
            let mut row = json!({"pid":9,"kind":"event","name":"work"});
            row.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            input.push_str(&row.to_string());
            input.push('\n');
        }
        std::fs::write(dir.path().join("tasks.jsonl"), input).unwrap();
        source.drain(
            9,
            "instance",
            50,
            true,
            &mut Some(&mut |_, rows| {
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0]["event_id"], 1);
                assert_eq!(rows[1]["event_id"], 2);
                Ok(())
            }),
            &mut |_, _| panic!(),
        );
        assert_eq!(source.accepted, 2);
        assert_eq!(source.failed, 2);
    }

    #[test]
    fn task_batches_stop_at_boundaries_and_reject_failed_members_together() {
        let dir = tempfile::tempdir().unwrap();
        let offer =
            json!({"available":true,"id":"node.tasks","required":true,"generation":"worker"});
        let mut source = Source::start(&offer, dir.path()).unwrap();
        let data = (1..=132)
            .map(|sequence| {
                let kind = match sequence {
                    1 => "start",
                    132 => "end",
                    _ => "event",
                };
                json!({"pid":9,"kind":kind,"operation":"interval","name":"tasks",
                "sequence":sequence,"producer":"worker-1"})
                .to_string()
                    + "\n"
            })
            .collect::<String>();
        std::fs::write(dir.path().join("tasks.jsonl"), data).unwrap();
        let seen = std::cell::RefCell::new(Vec::new());
        source.drain(
            9,
            "instance",
            50,
            true,
            &mut Some(&mut |id, rows| {
                assert_eq!(id, "node.tasks");
                assert!(rows.iter().all(|row| row["source_generation"] == "worker"));
                seen.borrow_mut()
                    .push((rows[0]["sequence"].as_u64().unwrap(), rows.len()));
                ensure!(rows.len() != 128, "destination full");
                Ok(())
            }),
            &mut |_, row| {
                seen.borrow_mut()
                    .push((row["sequence"].as_u64().unwrap(), 1));
                Ok(())
            },
        );
        assert_eq!(*seen.borrow(), [(1, 1), (2, 128), (130, 2), (132, 1)]);
        let result = source.finish(dir.path(), 9, true, 55, &mut |_, _| Ok(()));
        assert_eq!(result["status"], "partial");
        assert_eq!(result["reason"], "destination full");
        assert_eq!(result["observations"], 4);
        assert_eq!(result["rejected"], 128);
        assert_eq!(result["open_operations"], json!([]));
    }

    #[test]
    fn missing_tracepoint_event_keeps_remaining_calls_and_exposes_loss() {
        let dir = tempfile::tempdir().unwrap();
        let offer = json!({"available":true,"id":"ruby.calls","required":true});
        let mut source = Source::start(&offer, dir.path()).unwrap();
        let data = concat!(
            r#"{"pid":9,"name":"work","kind":"total","value":1,"unit":"calls","events":3,"complete":true}"#,
            "\n",
            r#"{"pid":9,"name":"call","kind":"event","sequence":1,"worker":2,"fiber":3,"source_ns":10}"#,
            "\n",
            r#"{"pid":9,"name":"return","kind":"event","sequence":3,"worker":2,"fiber":3,"source_ns":20}"#,
            "\n"
        );
        std::fs::write(dir.path().join("ruby.jsonl"), data).unwrap();
        let mut rows = vec![];
        source.drain(9, "instance", 50, true, &mut None, &mut |_, row| {
            rows.push(row);
            Ok(())
        });
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2]["sequence"], 3);
        let summary = source.finish(dir.path(), 9, true, 55, &mut |_, _| Ok(()));

        assert_eq!(summary["status"], "partial");
        assert_eq!(summary["missing_sequence_numbers"], 1);
        assert_eq!(summary["reason"], "producer sequence gap");
    }

    #[test]
    fn sleeping_thread_counters_can_start_after_the_first_read() {
        let dir = tempfile::tempdir().unwrap();
        for ran in [false, true] {
            let mut source = Source::start(
                &json!({"id":"hardware","available":true,"required":true,"delivery":"periodic"}),
                dir.path(),
            )
            .unwrap();
            let mut emit = |_: &str, _: Value| Ok(());
            source.publish_snapshots(
                [json!({"name":"counter_unscheduled","kernel_event_id":7,"running_ns":0})],
                0,
                1,
                &mut None,
                &mut emit,
            );
            assert!(!source.failed_required());
            if ran {
                source.publish_snapshots(
                    [json!({"name":"cycles","kernel_event_id":7,"running_ns":4,"value":17})],
                    10,
                    11,
                    &mut None,
                    &mut emit,
                );
            }
            let summary = source.finish(dir.path(), 99, true, 20, &mut emit);
            if ran {
                assert_eq!(summary["status"], "complete");
            } else {
                assert_eq!(summary["status"], "partial");
                assert_eq!(summary["unscheduled_event_ids"], json!([7]));
            }
        }
    }
}
