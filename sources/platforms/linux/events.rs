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

// linux/perf_event.h, enum perf_sw_ids. The software PMU does not
// enumerate these selectors under its sysfs events directory.
const SOFTWARE: u32 = 1;
fn software() -> impl Iterator<Item = Event> {
    [
        (0, "CPU_CLOCK"),
        (1, "TASK_CLOCK"),
        (2, "PAGE_FAULTS"),
        (3, "CONTEXT_SWITCHES"),
        (4, "CPU_MIGRATIONS"),
        (5, "PAGE_FAULTS_MIN"),
        (6, "PAGE_FAULTS_MAJ"),
        (7, "ALIGNMENT_FAULTS"),
        (8, "EMULATION_FAULTS"),
        (11, "CGROUP_SWITCHES"),
    ]
    .into_iter()
    .map(|(selector, name)| {
        let mut event = Event::new(
            format!("sw_{}", name.to_ascii_lowercase()),
            SOFTWARE,
            selector,
            json!({"type":"PERF_TYPE_SOFTWARE","event":format!("PERF_COUNT_SW_{name}")}),
        );
        event.native["unit"] = json!(event.unit());
        event.native["user_sampling"] = json!(!event.scheduler());
        event.native["period_reported"] = json!(event.clock());
        if event.scheduler() {
            event.privilege_filter = "kernel".into();
            event.native["access"] = json!("scheduler event. counting requires explicit kernel or user_kernel. cgroup switches also require CONFIG_CGROUP_PERF");
        } else if event.clock() {
            event.native["access"] = json!("user selects sample context. cumulative clock includes scheduled kernel time and cannot isolate privilege modes");
        } else {
            event.native["access"] = json!("event generation depends on kernel and architecture. zero alone cannot prove support");
        }
        event
    })
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Event {
    pub name: String,
    pub event_type: u32,
    pub selector: u64,
    pub config1: u64,
    pub config2: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config3: Option<u64>,
    pub privilege_filter: String,
    pub pmu: Option<String>,
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<i32>,
    pub native: Value,
}

impl Event {
    fn scheduler(&self) -> bool {
        self.event_type == SOFTWARE && matches!(self.selector, 3 | 4 | 11)
    }

    fn clock(&self) -> bool {
        self.event_type == SOFTWARE && self.selector <= 1
    }

    pub(crate) fn unit(&self) -> &'static str {
        if self.clock() { "ns" } else { "count" }
    }

    fn new(name: String, event_type: u32, selector: u64, native: Value) -> Self {
        Self {
            name,
            event_type,
            selector,
            native,
            config1: 0,
            config2: 0,
            config3: None,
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
        let generic = events().chain(software()).find(|e| e.name == name);
        let known = generic.is_some();
        let mut event = generic.unwrap_or_else(|| Self::new(name.to_owned(), 0, 0, Value::Null));
        if request.get("pmu").is_some() {
            ensure!(
                event.event_type != SOFTWARE,
                "software selectors cannot bind a CPU PMU"
            );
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
        ensure!(
            !event.scheduler()
                || matches!(
                    request["privilege_filter"].as_str(),
                    Some("kernel" | "user_kernel")
                ),
            "scheduler counters require explicit kernel or user_kernel privilege_filter"
        );
        ensure!(
            !event.clock() || event.privilege_filter != "kernel",
            "software clocks cannot isolate kernel time"
        );
        Ok(event)
    }

    pub(super) fn attr(&self, sampling: bool) -> [u64; 17] {
        // perf_event_attr v8 adds config3 at byte 128. Keep the existing
        // v1 counting and v5 sampling ABI unless a selected term uses it.
        let mut attr = [0; 17];
        let size = match self.config3 {
            Some(word) => {
                attr[16] = word;
                136u64
            }
            None if sampling => 112,
            None => 72,
        };
        attr[0] = (size << 32) | u64::from(self.event_type);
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
        attr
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
        "kernel_policy":pmu::policy(std::path::Path::new("/proc/sys/kernel")),
        "events":events().collect::<Vec<_>>(),"pmus":pmu::inventory(),"topology":topology::inventory(),
        "software_events":software().collect::<Vec<_>>(),
        "software_omitted":[
            {"event":"PERF_COUNT_SW_DUMMY","selector":9,"reason":"no count or overflow event"},
            {"event":"PERF_COUNT_SW_BPF_OUTPUT","selector":10,"reason":"requires a separate BPF producer. unsupported by this collector"}
        ],
        "modes":{"hardware":{"counting":"linux_events","max_events":64,"privilege_filters":["user","kernel","user_kernel"],
            "group":"equal nonempty group labels require one kernel group. no fallback to independent events",
            "cpu":"optional logical CPU number. filters task counting without changing affinity. groups require equal CPU, PMU and privilege filter",
            "terms":"unsigned field values from pmus.devices.<pmu>.format. fill each ? in an alias using its field name. no implicit scale"},
            "linux.perf":{"sampling":"linux_sample","scope":"observed root process threads","privilege_filter":"user","period":"nanoseconds for software clocks, events otherwise","default":"software task clock","precise_ip":"hardware only"}},
        "coverage":"generic and software selectors are candidates from linux/perf_event.h. platform aliases depend on driver, model, CPU type and layout. per-task reads exclude system-wide and uncore PMUs"})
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
    ensure!(
        event.event_type != SOFTWARE || precise_ip == 0,
        "software events require precise_ip=0"
    );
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
    // Linux perf_swevent_event treats PERF_SAMPLE_PERIOD as an instruction
    // to overflow on every software occurrence in fixed-period mode.
    // Software clocks use hrtimers, so they can still report the period.
    pub(crate) fn omit_period(&self) -> bool {
        self.event.event_type == SOFTWARE && !self.event.clock()
    }

    // The kernel sample ABI is the same for the software clock and hardware
    // overflow records. A hardware period counts events, never nanoseconds.
    pub(super) fn describe(&self, row: &mut Value) {
        row["provider"] = json!("perf_event_open");
        row["mode"] = json!("sampling");
        row["event"] = json!(self.event.name);
        row["definition"] = json!(self.event);
        row["privilege_filter"] = json!("user");
        let clock = self.event.clock();
        row[if clock {
            "requested_period_ns"
        } else {
            "requested_period_events"
        }] = json!(self.period);
        row["precise_ip"] = json!(self.precise_ip);
        if !clock && let Some(period) = row.as_object_mut().unwrap().remove("period_ns") {
            row["period_events"] = period;
        }
        if row["kind"] == "sample" {
            row["name"] = json!(self.event.name);
            if self.omit_period() {
                row["period_reported"] = json!(false);
            }
            row["exact_ip"] = json!(
                row["perf_misc"]
                    .as_u64()
                    .is_some_and(|misc| misc & (1 << 14) != 0)
            );
        } else if row["name"] == "perf_summary" {
            if !clock && let Some(raw) = row.as_object_mut().unwrap().remove("raw_ns") {
                row["raw_count"] = raw;
            }
            row["counter_width"] = json!("unknown");
            row["extension"] = json!("kernel");
            row["reported_width"] = json!(64);
            if row["running_ns"] == 0 {
                row["gap"] = json!("sample event never scheduled");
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

#[test]
fn software_modes_do_not_silently_opt_in_to_privileged_events() {
    for name in [
        "sw_context_switches",
        "sw_cpu_migrations",
        "sw_cgroup_switches",
    ] {
        assert!(Event::parse(&json!(name)).is_err());
        assert!(Event::parse(&json!({"name":name, "privilege_filter":"user"})).is_err());
        let event = Event::parse(&json!({"name":name,"privilege_filter":"kernel"})).unwrap();
        assert!(event.scheduler());
        let attr = event.attr(false);
        assert_eq!(attr[0] as u32, SOFTWARE);
        assert_eq!(attr[5], (1 << 4) | (1 << 6));
        assert!(sampling(&json!({"event":event.name,"period":10})).is_err());
    }
    for name in ["sw_dummy", "sw_bpf_output"] {
        assert!(Event::parse(&json!(name)).is_err());
    }
    assert!(Event::parse(&json!({"name":"sw_task_clock","privilege_filter":"kernel"})).is_err());
    assert!(Event::parse(&json!({"name":"sw_task_clock","pmu":"cpu"})).is_err());
    assert!(sampling(&json!({"event":"sw_page_faults","period":11,"precise_ip":1})).is_err());
    for name in ["sw_task_clock", "sw_cpu_clock", "sw_page_faults"] {
        let sampler = sampling(&json!({"event":name,"period":19})).unwrap();
        let mut sample = json!({"kind":"sample"});
        if name != "sw_page_faults" {
            sample["period_ns"] = json!(20);
        }
        let mut summary = json!({"kind":"event","name":"perf_summary","raw_ns":213});
        sampler.describe(&mut sample);
        sampler.describe(&mut summary);
        assert_eq!(sample["name"], name);
        if name == "sw_page_faults" {
            assert_eq!(sample["period_reported"], false);
            assert_eq!(sample["requested_period_events"], 19);
            assert!(sample["period_events"].is_null());
            assert_eq!(summary["raw_count"], 213);
            assert!(sample["period_ns"].is_null());
        } else {
            assert_eq!(sample["period_ns"], 20);
            assert_eq!(sample["requested_period_ns"], 19);
            assert_eq!(summary["raw_ns"], 213);
            assert!(sample["period_events"].is_null());
        }
    }
}
