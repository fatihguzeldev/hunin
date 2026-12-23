mod late;
use super::*;
use crate::rolling_window::Window;
use hunin_project::{Change, id};
use std::collections::{BTreeMap, VecDeque};

const ROWS: (u64, u64, u64) = (1, 10_000, 500_000);
// Capacity includes the encoded observation, its identity and the source.
// A 4 KiB floor leaves room for an ordinary process snapshot. Variable-size
// rows can still exceed the chosen budget and report a delivery failure.
const BYTES: (u64, u64, u64) = (4096, 8 << 20, 64 << 20);
const METRICS: usize = 256;

pub fn properties() -> Value {
    let bound = |(lower, default, upper)| json!({"type":"integer","minimum":lower,"default":default,"maximum":upper});
    json!({"max_rows":bound(ROWS),"max_bytes":bound(BYTES)})
}

pub fn discover(args: &Value) -> Result<Value> {
    let mut inventory = hunin_capture::candidates(args)?;
    let mut limits = properties();
    limits["max_metrics"] = json!(METRICS);
    limits["max_coverage_checks"] = json!(late::MAX_PENDING);
    limits["monitor"] = json!(
        "current metrics, receipt freshness, source status, gaps, evictions and first_ns through last_ns by source"
    );
    limits["save"] = json!(
        "session monotonic [start_ns,end_ns) from rows retained when the request is processed. eviction and late arrivals can leave gaps. save before analysis"
    );
    inventory["rolling"] = limits;
    Ok(inventory)
}

struct Entry {
    source: String,
    row: Value,
    time: u64,
    bounds: (i128, i128),
    size: usize,
}
pub struct Buffer {
    entries: VecDeque<Entry>,
    pending: late::Pending,
    used: usize,
    max_bytes: usize,
    max_rows: usize,
    evicted: u64,
    metrics: Value,
    windows: BTreeMap<String, Window>,
    interval_ns: Option<u64>,
    omitted_metrics: u64,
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
    ensure!(active["work"]["state"] != "closing", "observation ended");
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
        let bound = |k: &str, (lower, default, upper): (u64, u64, u64)| -> Result<usize> {
            let n = match spec.get(k) {
                Some(v) => v.as_u64().context("expected buffer size")?,
                None => default,
            };
            ensure!(
                (lower..=upper).contains(&n),
                "invalid rolling {k}, expected {lower}..={upper}"
            );
            Ok(n as usize)
        };
        ensure!(
            spec.as_object().is_some_and(|m| m
                .keys()
                .all(|k| matches!(k.as_str(), "max_rows" | "max_bytes"))),
            "invalid rolling configuration"
        );
        Ok(Self {
            max_rows: bound("max_rows", ROWS)?,
            max_bytes: bound("max_bytes", BYTES)?,
            used: 0,
            evicted: 0,
            entries: VecDeque::new(),
            pending: late::Pending::default(),
            metrics: json!({}),
            windows: BTreeMap::new(),
            interval_ns: None,
            omitted_metrics: 0,
        })
    }
    pub fn configure(&mut self, review: &Value) {
        self.interval_ns = review["interval_ms"]
            .as_u64()
            .and_then(|n| n.checked_mul(1_000_000));
        for source in review["sources"].as_array().into_iter().flatten() {
            if let Some(id) = source["id"].as_str() {
                let window = self.windows.entry(id.to_owned()).or_default();
                window.periodic = source["delivery"] == "periodic";
                window.monitoring = source["monitoring"].clone();
                window.state = if source["available"] == true {
                    "pending"
                } else {
                    "unavailable"
                };
            }
        }
    }
    pub fn change(&mut self, row: &Value) {
        if row["status"] != "applied" {
            return;
        }
        if let Some(id) = row["source"].as_str() {
            let window = self.windows.entry(id.into()).or_default();
            window.monitoring = row["monitoring"].clone();
            window.state = if row["action"] == "remove_source" {
                "removed"
            } else {
                "pending"
            };
            self.metrics
                .as_object_mut()
                .unwrap()
                .retain(|_, metric| metric["source"] != id);
        }
    }
    pub fn push(&mut self, source: &str, mut row: Value) -> Result<()> {
        let time = row["time_ns"]
            .as_u64()
            .context("observation has no selectable rolling timestamp")?;
        let bounds = hunin_analysis::point_bounds(&row)?.context("missing rolling timestamp")?;
        if row.get("event_id").is_none() {
            row["event_id"] = json!(id());
        }
        let size = serde_json::to_vec(&row)?.len() + source.len();
        ensure!(size <= self.max_bytes, "observation exceeds rolling limit");
        while self.used + size > self.max_bytes || self.entries.len() >= self.max_rows {
            let old = self.entries.pop_front().context("inconsistent buffer")?;
            self.used -= old.size;
            self.windows
                .get_mut(&old.source)
                .unwrap()
                .evict(old.time, old.bounds);
            self.evicted += 1;
        }
        let window = self.windows.entry(source.to_owned()).or_default();
        window.insert(time, &row);
        if let Some(name) = row["name"].as_str()
            && matches!(row["kind"].as_str(), Some("metric" | "gauge" | "value"))
            && window.declares(name, &row)
        {
            let worker = row.get("worker").or_else(|| row.get("handle"));
            let label = json!([
                source,
                row["source_generation"],
                row["target"],
                worker,
                row["device"],
                row["kernel_event_id"],
                name
            ])
            .to_string();
            if self.metrics.get(&label).is_some()
                || self.metrics.as_object().unwrap().len() < METRICS
            {
                let mut metric = json!({
                    "source":source,"name":name,"worker":worker,"identity":row["identity"],
                    "value":row["value"],"unit":row["unit"],"time_ns":time,"scope":row["scope"],"target":row["target"],
                    "periodic":window.periodic,"received_monotonic_ns":hunin_capture::host_monotonic_ns()
                });
                for key in [
                    "time_bounds",
                    "kernel_event_id",
                    "cpu_filter",
                    "privilege_filter",
                    "group",
                    "pmu",
                    "running_ns",
                    "enabled_ns",
                    "reset",
                    "scaled",
                    "multiplexed",
                    "device",
                    "continuous",
                    "continuity",
                    "quantity",
                    "generation",
                    "begin_source_ns",
                    "end_source_ns",
                    "clock",
                    "clock_origin_ns",
                    "read_start_ns",
                    "alignment_uncertainty_ns",
                    "uncertainty_ns",
                ] {
                    if let Some(value) = row.get(key) {
                        metric[key] = value.clone();
                    }
                }
                self.metrics[label] = metric;
            } else {
                self.omitted_metrics += 1;
            }
        }
        self.used += size;
        self.entries.push_back(Entry {
            time,
            bounds,
            source: source.into(),
            row,
            size,
        });
        Ok(())
    }
    pub fn check_coverage(&mut self, db: &mut Project, owner: &str, secret: &str) -> Result<()> {
        if let Some(entry) = self.entries.back() {
            self.pending.observe(entry, db, owner, secret)?;
        }
        Ok(())
    }
    pub fn monitor(&self) -> Value {
        let sources: BTreeMap<_, _> = self
            .windows
            .iter()
            .map(|(k, w)| (k, w.describe()))
            .collect();
        json!({"pending_coverage_checks":self.pending.len(),"max_coverage_checks":late::MAX_PENDING,"sources":sources,"interval_ns":self.interval_ns,"omitted_metric_updates":self.omitted_metrics,"temporary":true,"available_rows":self.entries.len(),"bytes":self.used,"max_rows":self.max_rows,"max_bytes":self.max_bytes,"evictions":self.evicted,"first_ns":self.windows.values().filter_map(Window::first).min(),"last_ns":self.windows.values().filter_map(Window::last).max(),"metrics":self.metrics})
    }
    pub fn save(&mut self, db: &mut Project, owner: &str, secret: &str, cmd: &Value) -> Result<()> {
        let (start, end) = bounds(cmd)?;
        ensure!(
            self.pending.len() < late::MAX_PENDING,
            "rolling coverage check limit reached"
        );
        let target = id();
        db.change(|c| {
            c.authorized(owner, secret)?;
            let outcome = self.copy(c, owner, &target, start, end)?;
            c.settle(owner, cmd.clone(), outcome)
        })?;
        self.pending.track(target, start, end);
        Ok(())
    }
    pub fn finish(&mut self, db: &mut Project, owner: &str, secret: &str) -> Result<()> {
        // Close admission under the same writer lock as control(). A target
        // can exit after the last poll, while an authorized save is in flight.
        db.finalize(|c| {
            c.authorized(owner, secret)?;
            let mut session = c.get(owner)?;
            session["work"]["state"] = json!("closing");
            c.put(session)?;
            Ok(())
        })?;
        while let Some(cmd) = db.read(None, |v| {
            v.authorized(owner, secret)?;
            v.control(owner)
        })? {
            let outcome = if cmd["action"] == "save" {
                match self.save(db, owner, secret, &cmd) {
                    Ok(()) => continue,
                    Err(error) => json!({"status":"failed","reason":error.to_string()}),
                }
            } else {
                json!({"status":"unconfirmed","action":cmd["action"],"reason":"observer ended before delivery was confirmed"})
            };
            db.finalize(|c| {
                c.authorized(owner, secret)?;
                c.settle(owner, cmd, outcome)
            })?;
        }
        Ok(())
    }
    fn copy(&self, c: &Change, owner: &str, target: &str, start: u64, end: u64) -> Result<Value> {
        let mut item=c.put(json!({"id":target,"kind":"recording","origin":"rolling","session":owner,"status":"active","interval":[start,end],"clock":"session monotonic ns","links":[owner]}))?;
        let mut kept = 0;
        let mut included = BTreeMap::<&str, Window>::new();
        // The worker freezes membership for the entire transaction. A new
        // observation cannot evict a member during publication.
        for e in &self.entries {
            let selected = included.entry(&e.source).or_default();
            if !selected.select(e.time, &e.row, e.bounds, start..end) {
                continue;
            }
            c.publish(
                target,
                &e.source,
                e.row["source_generation"].as_str().unwrap_or(owner),
                &id(),
                std::slice::from_ref(&e.row),
                None,
            )?;
            kept += 1;
        }
        ensure!(kept > 0, "no observations retained in this interval");
        let empty = Window::default();
        let actual: BTreeMap<_, _> = self
            .windows
            .iter()
            .map(|(key, w)| {
                (
                    key,
                    w.selection(included.get(key.as_str()).unwrap_or(&empty), start, end),
                )
            })
            .collect();
        let coverage = if actual
            .values()
            .any(|source| source["coverage"] == "partial")
        {
            "partial"
        } else {
            "unknown"
        };
        item["status"] = json!("partial");
        item["summary"] = json!({"selected_sources":actual,"delivery":"complete","coverage":coverage,"rows":kept,"evictions":self.evicted,"interval":[start,end],"selection":"start_ns <= time_ns < end_ns","source_plan":c.get(owner)?["plan"]});
        c.put(item)?;
        Ok(json!({"status":"saved","recording":target,"rows":kept,"coverage":coverage}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_finishes_requested_windows_including_final_delivery_only() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Project::init(dir.path(), None)?;
        let mut buffer = Buffer::new(&json!({}))?;
        let args = json!({"id":"session","action":"save","start_ns":1,"end_ns":3});
        let (bad, saved) = db.change(|c| {
            c.put(
                json!({"id":"session","kind":"recording","status":"active","plan":{"rolling":{}}}),
            )?;
            c.reserve("session", "secret")?;
            c.claim("session", "secret")?;
            let bad = control(
                c,
                &json!({"id":"session","action":"save","start_ns":10,"end_ns":12}),
            )?;
            control(c, &json!({"id":"session","action":"stop"}))?;
            Ok((bad, control(c, &args)?))
        })?;
        for time in [2, 4] {
            buffer.push(
                "process",
                json!({"kind":"metric","name":"cpu_time","value":time,"unit":"ns","time_ns":time}),
            )?;
        }
        buffer.finish(&mut db, "session", "secret")?;
        assert!(db.change(|c| control(c, &args)).is_err());
        db.read(None, |v| {
            assert!(v.control("session")?.is_none());
            assert_eq!(v.get(text(&bad, "id")?)?["status"], "failed");
            let result = v.get(text(&saved, "id")?)?;
            assert_eq!(result["status"], "saved");
            assert_eq!(result["outcome"]["rows"], 1);
            Ok(())
        })
    }

    #[test]
    fn overlapping_saves_retain_the_original_distribution_after_wrap() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Project::init(dir.path(), None)?;
        db.change(|c| c.put(json!({"id":"buffer","kind":"recording","status":"active"})))?;
        let mut buffer = Buffer::new(&json!({"max_rows":3}))?;
        for (time, value, leaf) in [(1, 2, "A"), (2, 30, "B"), (3, 4, "A")] {
            buffer.push(
                "stacks",
                json!({"time_ns":time,"stack":[leaf],"value":value,"unit":"ns"}),
            )?;
        }
        db.change(|c| buffer.copy(c, "buffer", "a", 1, 3))?;
        db.change(|c| buffer.copy(c, "buffer", "b", 2, 4))?;
        for time in 4..7 {
            buffer.push("stacks", json!({"time_ns":time,"value":100}))?;
        }
        assert_eq!(buffer.monitor()["evictions"], 3);
        drop(db);
        Project::open(dir.path(), false)?.read(None, |v| {
            let mut rows = v.rows("a", None)?;
            rows.extend(v.rows("b", None)?);
            assert_ne!(rows[1]["_row"], rows[2]["_row"]);
            assert_eq!(rows[1]["_origin"], rows[2]["_origin"]);
            for (population, expected) in [
                ("rows", json!([66, 16.5, 17, 30])),
                ("events", json!([36, 12, 4, 4])),
            ] {
                let selection =
                    json!({"op":"distribution","population":population,"percentiles":[60]});
                let result = hunin_analysis::query(&rows, &selection)?;
                let stats = &result["rows"][0];
                assert_eq!(
                    json!([
                        stats["sum"],
                        stats["mean"],
                        stats["median"],
                        stats["percentiles"]["60"]
                    ]),
                    expected
                );
            }
            let leaf = hunin_analysis::query(&rows, &json!({"op":"paths","leaf":"A"}))?;
            assert_eq!(leaf["total"], 6);
            assert_eq!(leaf["filtered_weight"], 30);
            let left =
                hunin_analysis::query(&rows, &json!({"op":"ranking","where":{"_recording":"a"}}))?;
            assert_eq!(left["total"], 32);
            assert_eq!(left["filtered_weight"], 4);
            Ok(())
        })
    }

    #[test]
    fn same_counter_name_with_different_filters_keeps_its_identity() -> Result<()> {
        let mut buffer = Buffer::new(&json!({}))?;
        let mut rows = Vec::new();
        for (cpu, privilege) in [(0, "user"), (1, "user"), (1, "kernel")] {
            rows.push(json!({"name":"cycles","unit":"count","cpu_filter":cpu,
                "pmu":"test","privilege_filter":privilege}));
        }
        buffer.change(
            &json!({"status":"applied","action":"add_source","source":"hardware",
            "monitoring":{"metrics":{},"counters":rows}}),
        );
        for time in [1, 2] {
            for (i, event) in rows.iter().enumerate() {
                let mut row = event.clone();
                row["kind"] = json!("metric");
                row["kernel_event_id"] = json!(100 + i);
                row["value"] = json!(i + time);
                row["time_ns"] = json!(time);
                buffer.push("hardware", row)?;
            }
        }
        let report = buffer.monitor();
        let readings = report["metrics"].as_object().unwrap();
        assert_eq!(readings.len(), 3);
        for (i, event) in rows.iter().enumerate() {
            let reading = readings
                .values()
                .find(|r| r["kernel_event_id"] == 100 + i)
                .unwrap();
            assert_eq!(reading["value"], i + 2);
            for field in ["cpu_filter", "privilege_filter", "pmu"] {
                assert_eq!(reading[field], event[field]);
            }
        }
        Ok(())
    }

    #[test]
    fn monitor_uses_live_source_declarations_and_separates_devices() -> Result<()> {
        let mut buffer = Buffer::new(&json!({}))?;
        buffer.change(
            &json!({"status":"applied","action":"add_source","source":"linux.disk",
            "monitoring":{"metrics":{"disk_in_flight":"requests"}}}),
        );
        for (device, value) in [("a:1", 1), ("b:1", 2), ("b:1", 3)] {
            buffer.push(
                "linux.disk",
                json!({"kind":"gauge","name":"disk_in_flight","device":device,
                "target":"system","time_ns":value,"value":value,"unit":"requests"}),
            )?;
        }
        for (name, unit) in [("unexpected", "requests"), ("disk_in_flight", "bytes")] {
            buffer.push(
                "linux.disk",
                json!({"kind":"metric","name":name,"device":"c",
                "target":"system","time_ns":4,"value":1,"unit":unit}),
            )?;
        }
        let readings = buffer.monitor();
        let metrics = readings["metrics"].as_object().unwrap();
        assert_eq!(metrics.len(), 2);
        assert!(
            metrics
                .values()
                .any(|m| m["device"] == "a:1" && m["value"] == 1)
        );
        assert!(
            metrics
                .values()
                .any(|m| m["device"] == "b:1" && m["value"] == 3)
        );
        Ok(())
    }

    #[test]
    fn monitor_keeps_each_worker_separate() -> Result<()> {
        let mut buffer = Buffer::new(&json!({}))?;
        buffer.configure(&json!({"sources":[{"id":"threads","available":true,
            "monitoring":{"metrics":{"thread_cpu_time":"ns"}}}]}));
        for worker in ["a", "b", "a"] {
            buffer.push("threads",json!({"kind":"metric","name":"thread_cpu_time","worker":worker,"target":"pid1","time_ns":2,"value":3,"unit":"ns"}))?;
        }
        assert_eq!(buffer.monitor()["metrics"].as_object().unwrap().len(), 2);
        buffer.change(&json!({"status":"applied","action":"remove_source","source":"threads"}));
        assert_eq!(buffer.monitor()["metrics"], json!({}));
        assert_eq!(buffer.monitor()["sources"]["threads"]["state"], "removed");
        Ok(())
    }
}
