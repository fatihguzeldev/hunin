// Resolve names once against the reviewed PMU definitions. Opening a file
// descriptor and scheduling an event remain separate checks on a bound task.
mod group;
mod pmu;
pub(super) mod topology;

use super::*;
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read},
};

pub(crate) use group::Set;

const HARDWARE: &[(&str, &str)] = &[
    ("cycles", "CPU_CYCLES"),
    ("instructions", "INSTRUCTIONS"),
    ("cache_references", "CACHE_REFERENCES"),
    ("cache_misses", "CACHE_MISSES"),
    ("branches", "BRANCH_INSTRUCTIONS"),
    ("branch_misses", "BRANCH_MISSES"),
    ("bus_cycles", "BUS_CYCLES"),
    ("stalled_cycles_frontend", "STALLED_CYCLES_FRONTEND"),
    ("stalled_cycles_backend", "STALLED_CYCLES_BACKEND"),
    ("reference_cycles", "REF_CPU_CYCLES"),
];

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Event {
    pub name: String,
    pub event_type: u32,
    pub selector: u64,
    pub config1: u64,
    pub config2: u64,
    pub privilege_filter: String,
    pub pmu: Option<String>,
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<i32>,
    pub native: Value,
}

impl Event {
    fn new(name: String, event_type: u32, selector: u64, native: Value) -> Self {
        Self {
            name,
            event_type,
            selector,
            native,
            config1: 0,
            config2: 0,
            pmu: None,
            group: None,
            cpu: None,
            privilege_filter: "user".into(),
        }
    }

    fn parse(request: &Value) -> Result<Self> {
        let name = if let Some(name) = request.as_str() {
            name
        } else {
            let obj = request
                .as_object()
                .context("expected a Linux event name or definition")?;
            ensure!(
                obj.keys().all(|s| matches!(
                    s.as_str(),
                    "name" | "pmu" | "terms" | "group" | "privilege_filter" | "cpu"
                )),
                "unknown Linux event option"
            );
            request["name"]
                .as_str()
                .context("expected Linux event name")?
        };
        ensure!(valid_name(name), "invalid Linux event name");
        let generic = events().find(|e| e.name == name);
        let known = generic.is_some();
        let mut event = generic.unwrap_or_else(|| Self::new(name.to_owned(), 0, 0, Value::Null));
        if request.get("pmu").is_some() {
            pmu::bind(&mut event, request, known)?;
        } else {
            ensure!(
                known && request.get("terms").is_none(),
                "unknown generic Linux event {name} or missing pmu"
            );
        }
        if let Some(group) = request.get("group") {
            let group = group
                .as_str()
                .filter(|s| valid_name(s) && *s != "independent")
                .context("invalid perf group name")?;
            event.group = Some(group.to_owned());
        }
        if let Some(filter) = request.get("privilege_filter") {
            let filter = filter
                .as_str()
                .filter(|s| matches!(*s, "user" | "kernel" | "user_kernel"))
                .context("invalid privilege filter")?;
            event.privilege_filter = filter.to_owned();
        }
        Ok(event)
    }

    pub(super) fn attr(&self, attr: &mut [u64]) {
        attr[0] = ((std::mem::size_of_val(attr) as u64) << 32) | u64::from(self.event_type);
        attr[1] = self.selector;
        attr[5] = 1 << 6; // exclude hypervisor
        if self.privilege_filter == "user" {
            attr[5] |= 1 << 5;
        }
        if self.privilege_filter == "kernel" {
            attr[5] |= 1 << 4;
        }
        attr[7] = self.config1;
        attr[8] = self.config2;
    }
}

fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

fn events() -> impl Iterator<Item = Event> {
    let generic = HARDWARE.iter().enumerate().map(|(i, &(name, native))| {
        Event::new(
            name.to_owned(),
            0,
            i as u64,
            json!({"event":format!("PERF_COUNT_HW_{native}")}),
        )
    });
    let mut cache = vec![];
    // PERF_TYPE_HW_CACHE stores cache, operation and result in three bytes.
    for (kind, cache_name) in ["l1d", "l1i", "llc", "dtlb", "itlb", "bpu", "node"]
        .iter()
        .enumerate()
    {
        for (operation, (op, plural)) in [
            ("read", "reads"),
            ("write", "writes"),
            ("prefetch", "prefetches"),
        ]
        .iter()
        .enumerate()
        {
            for miss in [false, true] {
                let name = if miss {
                    format!("{cache_name}_{op}_misses")
                } else {
                    format!("{cache_name}_{plural}")
                };
                let selector = kind as u64 | ((operation as u64) << 8) | (u64::from(miss) << 16);
                cache.push(Event::new(name,3,selector,json!({"type":"PERF_TYPE_HW_CACHE","cache":cache_name,"operation":op,"result":if miss{"miss"}else{"access"}})));
            }
        }
    }
    generic.chain(cache)
}

pub(crate) fn inventory() -> Value {
    json!({"provider":"perf_event_open","scope":"leader_thread","privilege_filter":"user",
        "access":"not opened during discovery. the kernel checks each task and event",
        "events":events().collect::<Vec<_>>(),"pmus":pmu::inventory(),"topology":topology::inventory(),
        "modes":{"hardware":{"counting":"linux_events","max_events":64,"privilege_filters":["user","kernel","user_kernel"],
            "group":"equal nonempty group labels require one kernel group. no fallback to independent events",
            "cpu":"optional logical CPU number. filters task counting without changing affinity. groups require equal CPU, PMU and privilege filter",
            "terms":"nonnegative field values from pmus.devices.<pmu>.format. no implicit scale"},
            "linux.perf":{"sampling":"linux_sample","privilege_filter":"user","period":"events per requested sample","default":"software task clock"}},
        "coverage":"generic selectors are candidates. platform aliases depend on driver, model, CPU type and layout. per-task reads exclude system-wide and uncore PMUs"})
}

pub(crate) fn defaults() -> Vec<Event> {
    events().take(6).collect()
}

pub(crate) fn selection(plan: &Value) -> Result<Vec<Event>> {
    let Some(selection) = plan.get("linux_events") else {
        return Ok(defaults());
    };
    let selected = selection
        .as_array()
        .context("linux_events must be an array")?;
    ensure!(
        (1..=64).contains(&selected.len()),
        "expected 1 to 64 Linux events"
    );
    let mut seen = BTreeSet::new();
    let mut out = Vec::<Event>::new();
    let mut topology = None;
    for req in selected {
        let mut event = Event::parse(req)?;
        if let Some(request) = req.get("cpu") {
            let cpu = request
                .as_u64()
                .and_then(|v| i32::try_from(v).ok())
                .context("expected a nonnegative logical CPU number")?;
            topology::bind(
                &mut event,
                cpu,
                topology.get_or_insert_with(topology::inventory),
            )?;
        }
        ensure!(
            seen.insert((
                event.name.clone(),
                event.pmu.clone(),
                event.cpu,
                event.privilege_filter.clone()
            )),
            "duplicate Linux event {}",
            event.name
        );
        if let Some(group) = &event.group {
            for prior in out.iter().filter(|e| e.group == event.group) {
                ensure!(
                    prior.pmu == event.pmu
                        && prior.cpu == event.cpu
                        && prior.privilege_filter == event.privilege_filter,
                    "incompatible PMUs, CPUs or privilege filters in group {group}"
                );
            }
        }
        out.push(event);
    }
    Ok(out)
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Sampling {
    pub event: Event,
    pub period: u64,
    pub precise_ip: u64,
}

pub(crate) fn sampling(req: &Value) -> Result<Sampling> {
    let object = req.as_object().context("expected linux_sample object")?;
    ensure!(
        object
            .keys()
            .all(|k| matches!(k.as_str(), "event" | "period" | "precise_ip")),
        "unknown linux_sample option"
    );
    ensure!(
        req["event"].get("cpu").is_none(),
        "cpu filter requires counting mode"
    );
    let event = Event::parse(&req["event"])?;
    ensure!(
        event.group.is_none() && event.privilege_filter == "user",
        "linux_sample requires one user-mode event"
    );
    let period = req["period"]
        .as_u64()
        .filter(|p| (1..=i64::MAX as u64).contains(p))
        .context("invalid Linux sampling period")?;
    let precise_ip = match req.get("precise_ip") {
        None => 0,
        Some(v) => v
            .as_u64()
            .filter(|n| *n <= 3)
            .context("invalid Linux precise_ip")?,
    };
    Ok(Sampling {
        event,
        period,
        precise_ip,
    })
}

#[test]
fn cache_selector_keeps_operation_and_result_bytes_separate() {
    let chosen =
        selection(&json!({"linux_events":["dtlb_write_misses","stalled_cycles_frontend"]}))
            .unwrap();
    assert_eq!((chosen[0].event_type, chosen[0].selector), (3, 0x010103));
    assert_eq!((chosen[1].event_type, chosen[1].selector), (0, 7));
    assert_eq!(defaults().len(), 6);
    assert_eq!(events().count(), 52);
    for invalid in [
        json!([]),
        json!(["cycles", "cycles"]),
        json!(["9999"]),
        json!([2]),
        json!([{"name":"cycles","pmu":".."}]),
        json!([{"name":"cycles","unknown":true}]),
        json!([{"name":"cycles","group":"ipc"},{"name":"instructions","group":"ipc","privilege_filter":"kernel"}]),
    ] {
        assert!(selection(&json!({"linux_events":invalid})).is_err());
    }
}

impl Sampling {
    // The kernel sample ABI is the same for the software clock and hardware
    // overflow records. A hardware period counts events, never nanoseconds.
    pub(super) fn describe(&self, row: &mut Value) {
        row["provider"] = json!("perf_event_open");
        row["mode"] = json!("sampling");
        row["event"] = json!(self.event.name);
        row["definition"] = json!(self.event);
        row["privilege_filter"] = json!("user");
        row["requested_period_events"] = json!(self.period);
        row["precise_ip"] = json!(self.precise_ip);
        if let Some(period) = row.as_object_mut().unwrap().remove("period_ns") {
            row["period_events"] = period;
        }
        if row["kind"] == "sample" {
            row["name"] = json!(self.event.name);
            row["exact_ip"] = json!(
                row["perf_misc"]
                    .as_u64()
                    .is_some_and(|misc| misc & (1 << 14) != 0)
            );
        } else if row["name"] == "perf_summary" {
            if let Some(raw) = row.as_object_mut().unwrap().remove("raw_ns") {
                row["raw_count"] = raw;
            }
            row["counter_width"] = json!("unknown");
            row["extension"] = json!("kernel");
            row["reported_width"] = json!(64);
            if row["running_ns"] == 0 {
                row["gap"] = json!("hardware sample event never scheduled");
            }
        }
    }
}

#[test]
fn hardware_samples_preserve_event_period_without_inventing_cpu_time() {
    let source = sampling(&json!({"event":"branch_misses","period":5000,"precise_ip":2})).unwrap();
    let mut sample =
        json!({"kind":"sample","name":"task_clock","period_ns":5001,"perf_misc":16386});
    source.describe(&mut sample);
    assert_eq!(sample["name"], "branch_misses");
    assert_eq!(sample["exact_ip"], true);
    assert_eq!(sample["requested_period_events"], 5000);
    assert_eq!(sample["period_events"], 5001);
    assert!(sample.get("period_ns").is_none());
    let mut summary = json!({"kind":"event","name":"perf_summary","running_ns":0,"raw_ns":33});
    source.describe(&mut summary);
    assert!(summary["gap"].is_string());
    assert_eq!(summary["raw_count"], 33);
    assert!(summary.get("raw_ns").is_none() && summary.get("value").is_none());
    for bad in [
        json!({"event":"cycles","period":0}),
        json!({"event":"cycles","period":12,"precise_ip":4}),
        json!({"event":{"name":"cycles","privilege_filter":"kernel"},"period":12}),
        json!({"event":{"name":"cycles","cpu":0},"period":12}),
    ] {
        assert!(sampling(&bad).is_err());
    }
}
