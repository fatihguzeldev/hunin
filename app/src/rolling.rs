use super::*;
use hunin_project::{Change, id};
use std::collections::VecDeque;

struct Entry {
    source: String,
    row: Value,
    time: u64,
    size: usize,
}
pub struct Buffer {
    entries: VecDeque<Entry>,
    used: usize,
    max_bytes: usize,
    max_rows: usize,
    evicted: u64,
    lost_until: Option<u64>,
    metrics: Value,
}
fn bounds(cmd: &Value) -> Result<(u64, u64)> {
    let start = cmd["start_ns"].as_u64().context("missing start_ns")?;
    let end = cmd["end_ns"].as_u64().context("missing end_ns")?;
    ensure!(
        end > start,
        "expected a nonempty [start_ns,end_ns) interval"
    );
    Ok((start, end))
}
pub fn control(c: &Change, args: &Value) -> Result<Value> {
    let owner = text(args, "id")?;
    let active = c.get(owner)?;
    ensure!(workspace::active(&active["status"]), "work already settled");
    match text(args, "action")? {
        "pause" | "stop_admission" => {
            ensure!(
                active["kind"] == "experiment" && active["admission"] != "stop_admission",
                "expected an open schedule"
            );
            let mut item = active;
            if args["action"] == "pause" {
                ensure!(
                    item["status"] != "paused" && item["admission"] != "pause",
                    "pause already requested"
                );
                let timeout = args["timeout_ms"].as_u64().unwrap_or(60_000);
                ensure!(
                    (1..=3_600_000).contains(&timeout),
                    "pause timeout outside 1..3600000 ms"
                );
                item["pause_timeout_ms"] = json!(timeout);
            }
            item["admission"] = args["action"].clone();
            item["admission_request"] = args["request"].clone();
            c.put(item)?;
            return Ok(json!({"id":owner,"status":"requested","action":args["action"]}));
        }
        "cancel" => {
            let trial = c.get(text(args, "trial")?)?;
            ensure!(
                active["kind"] == "experiment"
                    && trial["kind"] == "recording"
                    && trial["origin"] == "trial"
                    && trial["status"] == "active"
                    && trial["experiment"] == owner
                    && trial["preview"]["mode"] != "attach",
                "expected the current owned trial"
            );
        }
        "terminate" => ensure!(
            active["kind"] == "recording" && active["preview"]["mode"] != "attach",
            "no owned target"
        ),
        "save" => {
            ensure!(active["plan"]["rolling"].is_object(), "no rolling session");
            bounds(args)?;
        }
        "add_source" | "remove_source" => {
            ensure!(
                active["kind"] == "recording" && active["origin"] == "local",
                "a running local recording is required"
            );
            hunin_capture::live_change(text(args, "source")?)?;
        }
        "stop" => {}
        _ => bail!("unknown control action"),
    }
    let handle = id();
    let command = json!({"id":handle,"kind":"control","status":"pending","action":args["action"],"owner":owner,"trial":args["trial"],"source":args["source"],"optional":args["optional"]==true,"start_ns":args["start_ns"],"end_ns":args["end_ns"]});
    c.enqueue(owner, command)?;
    Ok(json!({"id":handle,"status":"pending","owner":owner}))
}
impl Buffer {
    pub fn new(spec: &Value) -> Result<Self> {
        let bound = |k: &str, default: u64, upper: u64| -> Result<usize> {
            let n = match spec.get(k) {
                Some(v) => v.as_u64().context("expected buffer size")?,
                None => default,
            };
            ensure!(n > 0 && n <= upper, "invalid rolling {k}, maximum {upper}");
            Ok(n as usize)
        };
        ensure!(
            spec.as_object().is_some_and(|m| m
                .keys()
                .all(|k| matches!(k.as_str(), "max_rows" | "max_bytes"))),
            "invalid rolling configuration"
        );
        Ok(Self {
            max_rows: bound("max_rows", 10_000, 500_000)?,
            max_bytes: bound("max_bytes", 8 << 20, 64 << 20)?,
            used: 0,
            evicted: 0,
            lost_until: None,
            entries: VecDeque::new(),
            metrics: json!({}),
        })
    }
    pub fn push(&mut self, source: &str, mut row: Value) -> Result<()> {
        let time = row["time_ns"]
            .as_u64()
            .context("observation has no selectable rolling timestamp")?;
        if row.get("event_id").is_none() {
            row["event_id"] = json!(id());
        }
        let size = serde_json::to_vec(&row)?.len() + source.len();
        ensure!(size <= self.max_bytes, "observation exceeds rolling limit");
        while self.used + size > self.max_bytes || self.entries.len() >= self.max_rows {
            let old = self.entries.pop_front().context("inconsistent buffer")?;
            self.used -= old.size;
            self.lost_until = Some(self.lost_until.unwrap_or(0).max(old.time));
            self.evicted += 1;
        }
        if row["kind"] == "metric"
            && let Some(name) = row["name"].as_str()
        {
            let label = format!("{}:{}:{}", source, row["pid"], name);
            if self.metrics.get(&label).is_some() || self.metrics.as_object().unwrap().len() < 256 {
                self.metrics[label] = json!({"value":row["value"],"unit":row["unit"],"time_ns":time,"scope":row["scope"],"target":row["target"]});
            }
        }
        self.used += size;
        self.entries.push_back(Entry {
            time,
            source: source.into(),
            row,
            size,
        });
        Ok(())
    }
    pub fn monitor(&self) -> Value {
        json!({"temporary":true,"available_rows":self.entries.len(),"bytes":self.used,"max_rows":self.max_rows,"max_bytes":self.max_bytes,"evictions":self.evicted,"first_ns":self.entries.iter().map(|r|r.time).min(),"last_ns":self.entries.iter().map(|r|r.time).max(),"metrics":self.metrics})
    }
    pub fn save(&self, c: &Change, owner: &str, cmd: &Value) -> Result<Value> {
        let (start, end) = bounds(cmd)?;
        let target = id();
        let mut item=c.put(json!({"id":target,"kind":"recording","origin":"rolling","session":owner,"status":"active","interval":[start,end],"clock":"session monotonic ns","links":[owner]}))?;
        let mut kept = 0;
        // The worker freezes membership for the entire transaction. A new
        // observation cannot evict a member during publication.
        for e in self
            .entries
            .iter()
            .filter(|e| (start..end).contains(&e.time))
        {
            c.publish(
                &target,
                &e.source,
                e.row["source_generation"].as_str().unwrap_or(owner),
                &id(),
                std::slice::from_ref(&e.row),
                None,
            )?;
            kept += 1;
        }
        ensure!(kept > 0, "no observations retained in this interval");
        let coverage = if self.lost_until.is_some_and(|t| t >= start) {
            "partial"
        } else {
            "unknown"
        };
        item["status"] = json!("partial");
        item["summary"] = json!({"delivery":"complete","coverage":coverage,"rows":kept,"evictions":self.evicted,"interval":[start,end],"source_plan":c.get(owner)?["plan"]});
        c.put(item)?;
        Ok(json!({"status":"saved","recording":target,"rows":kept,"coverage":coverage}))
    }
}
