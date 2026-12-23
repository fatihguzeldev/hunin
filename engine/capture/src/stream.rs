use crate::sources::{Output, provider};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::Read,
    path::Path,
};

pub(crate) type Emit<'a> = dyn FnMut(&str, Value) -> Result<()> + 'a;
pub(crate) struct Source {
    pub id: String,
    pub clock_origin: Option<(u64, u64)>,
    offer: Value,
    pub enabled: bool,
    file: Option<File>,
    buf: Vec<u8>,
    remaining: u64,
    accepted: u64,
    failed: u64,
    pub last: Option<u64>,
    first: Option<u64>,
    reason: Option<String>,
    open: BTreeSet<String>,
    seen: BTreeSet<String>,
    sequence: Option<u64>,
    #[cfg(target_os = "linux")]
    pub symbols: crate::platforms::images::MainSymbols,
    completed: bool,
    pub values: BTreeMap<String, Value>,
    gaps: Vec<Value>,
    missed: u64,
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
            id,
            clock_origin: None,
            enabled,
            offer: offer.clone(),
            file,
            buf: vec![],
            remaining: 16 * 1024 * 1024,
            accepted: 0,
            failed: 0,
            last: None,
            first: None,
            reason: None,
            open: BTreeSet::new(),
            seen: BTreeSet::new(),
            sequence: None,
            #[cfg(target_os = "linux")]
            symbols: Default::default(),
            completed: false,
            values: BTreeMap::new(),
            gaps: vec![],
            missed: 0,
        })
    }
    pub fn remove(&mut self, at: u64) -> Value {
        self.enabled = false;
        self.offer["removed_ns"] = json!(at);
        self.reason
            .get_or_insert_with(|| "source removed before recording ended".into());
        self.offer["generation"].clone()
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
    pub fn gap(&mut self, previous: u64, current: u64, period: u64) {
        let missed = (current - previous) / period;
        if missed >= 2 {
            self.missed += missed - 1;
            if self.gaps.len() < 256 {
                self.gaps
                    .push(json!({"after_ns":previous,"before_ns":current,"missed":missed-1}))
            }
            self.reason.get_or_insert_with(|| "sampling gap".into());
        }
    }
    pub fn publish(&mut self, mut row: Value, at: u64, emit: &mut Emit) {
        if let Some(generation) = self.offer.get("generation") {
            row["source_generation"] = generation.clone();
        }
        match emit(&self.id, row) {
            Ok(()) => {
                self.accepted += 1;
                self.first.get_or_insert(at);
                self.last = Some(at);
            }
            Err(e) => self.reject(e),
        }
    }
    fn event(
        &mut self,
        line: &[u8],
        pid: u32,
        target: &str,
        now: u64,
        emit: &mut Emit,
    ) -> Result<()> {
        let mut row: Value = serde_json::from_slice(line)?;
        #[cfg(target_os = "linux")]
        if self.id == "linux.wall" {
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
                && row.get("source_generation").is_none()
                && row.get("target").is_none()
                && row.get("time_ns").is_none(),
            "reserved event field"
        );
        let name = row["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("missing name")?
            .to_owned();
        let kind = row["kind"].as_str().context("missing event kind")?;
        match kind {
            "start" | "end" => {
                let key = row["operation"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("missing operation ID")?
                    .to_owned();
                if kind == "start" {
                    ensure!(self.open.insert(key), "duplicate operation start")
                } else {
                    ensure!(self.open.remove(&key), "unmatched operation end")
                }
            }
            "value" | "metric" | "increment" | "total" | "gauge" => {
                ensure!(
                    row["value"].is_number() && row["unit"].as_str().is_some_and(|s| !s.is_empty()),
                    "invalid numeric report"
                )
            }
            "custom" => ensure!(row["value"].is_object(), "invalid custom fields"),
            "check" | "event" | "mark" | "sample" => (),
            _ => anyhow::bail!("unsupported event kind"),
        }
        if let Some(seq) = row["sequence"].as_u64() {
            ensure!(
                seq > self.sequence.unwrap_or(0),
                "duplicate or out of order sequence"
            );
            if seq != self.sequence.unwrap_or(0) + 1 {
                self.reject("producer sequence gap")
            }
            self.sequence = Some(seq);
            row["event_id"] = json!(seq);
        }
        if let Some(id) = row.get("event_id") {
            ensure!(self.seen.insert(id.to_string()), "duplicate event identity")
        }
        if row["dropped"].as_u64().unwrap_or(0) > 0 {
            self.reject("producer dropped events")
        }
        if let Some(v) = row.get("value") {
            self.values.insert(name, v.clone());
        }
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
            "python.wall" | "python.memory" | "linux.calls" | "linux.wall"
        ) && let Some((zero, uncertainty)) = self.clock_origin
            && let Some(stamp) = row["source_ns"]
                .as_u64()
                .and_then(|n| n.checked_sub(zero))
                .filter(|&t| t <= now + uncertainty)
        {
            row["time_ns"] = json!(stamp);
            row["clock"] = json!(if self.id.starts_with("linux.") {
                "CLOCK_MONOTONIC"
            } else {
                "time.monotonic_ns"
            });
            row["clock_origin_ns"] = json!(zero);
            row["alignment_uncertainty_ns"] = json!(uncertainty);
        }
        self.publish(row, now, emit);
        Ok(())
    }
    pub fn drain(&mut self, pid: u32, target: &str, now: u64, finalizing: bool, emit: &mut Emit) {
        if self.file.is_none() {
            return;
        }
        let mut buf = std::mem::take(&mut self.buf);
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
                self.reject("stream byte limit");
                self.file = None;
                buf.pop();
            }
            Ok(n) => self.remaining -= n as u64,
        }
        let mut start = 0;
        for (i, &byte) in buf.iter().enumerate() {
            if byte == b'\n' {
                if let Err(e) = self.event(&buf[start..i], pid, target, now, emit) {
                    self.reject(e)
                }
                start = i + 1;
            }
        }
        if finalizing && buf.len() != start {
            self.reject("incomplete last record")
        }
        self.buf = buf.split_off(start);
    }
    pub fn finish(mut self, dir: &Path, exited: bool, now: u64, emit: &mut Emit) -> Value {
        if self.enabled
            && let Some(Output::File(name, format)) = provider(&self.id).map(|p| p.output)
        {
            if !exited && self.id != "macos.sample" {
                self.reject("exit-only output pending, instrumentation may continue")
            } else {
                match original(&dir.join(name), 64 * 1024 * 1024) {
                    Ok((bytes, false)) if !bytes.is_empty() => {
                        let conversion = self.offer.get("conversion").cloned();
                        self.publish(json!({"artifact":{"format":format,"base64":STANDARD.encode(&bytes),"raw_only":conversion.is_some()}}),now,emit);
                        if let Some(spec) = conversion {
                            match crate::sources::convert(&spec,&bytes){
                                Ok(data)=>self.publish(json!({"artifact":{"format":spec["format"],"base64":STANDARD.encode(data)}}),now,emit),
                                Err(e)=>self.reject(e)
                            }
                        }
                    }
                    Ok(_) => self.reject("empty or oversized profile"),
                    Err(e) => self.reject(e),
                }
            }
        }
        if self.id == "safari.timeline" && !self.completed {
            self.reject("missing or incomplete document timing snapshot");
        }
        if self.id == "linux.wall" && !self.completed {
            self.reject("missing or incomplete native sample summary");
        }
        if self.id == "linux.calls" && !self.completed {
            self.reject("missing instrumented call summary");
        }
        if self.id.ends_with(".memory") && !self.completed {
            self.reject("missing final allocation snapshot");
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
        outcome["missed_intervals"] = json!(self.missed);
        outcome["open_operations"] = json!(self.open);
        outcome
    }
}
