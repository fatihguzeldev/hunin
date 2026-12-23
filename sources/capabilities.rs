//! Passive descriptions only. Reachability, program identity, hook conflicts
//! and actual device access are checked separately at preview and acquisition.
use super::{Output, Provider};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[cfg(target_os = "linux")]
pub fn selected_counters(monitoring: &mut Value, events: &[crate::platforms::events::Event]) {
    let mut metrics = json!({});
    let mut counters = Vec::with_capacity(events.len());
    let mut names = BTreeSet::new();
    for event in events {
        if names.insert(&event.name) {
            metrics[&event.name] = json!(event.unit());
        } else {
            // A repeated name cannot describe a single live reading.
            metrics.as_object_mut().unwrap().remove(&event.name);
        }
        counters.push(
            json!({"name":event.name,"unit":event.unit(),"cpu_filter":event.cpu,
            "pmu":event.pmu,"privilege_filter":event.privilege_filter,"group":event.group}),
        );
    }
    monitoring["metrics"] = metrics;
    monitoring["counters"] = json!(counters);
    monitoring["selection"] = json!("selected counters");
}

impl Provider {
    /// One slot per source that configures instrumentation at process launch.
    /// OS observers and late joins do not consume these slots.
    pub fn launch_instrumentation(&self) -> bool {
        self.modes.contains(&"prepared") && !self.modes.contains(&"attach")
    }

    pub fn live_change(&self) -> bool {
        matches!(self.output, Output::Process)
            && self.modes.contains(&"attach")
            && self.id != "linux.unwind"
    }
    pub fn rolling(&self) -> bool {
        matches!(self.output, Output::Process)
            || matches!(self.id, "python.wall" | "python.memory" | "linux.perf")
    }
    // Only scalar readings. Stack samples and event detail need a saved interval.
    pub fn monitoring(&self) -> Value {
        let mut offer = json!({"metrics":{},"updates":"status and retained bounds only"});
        if !self.rolling() {
            return Value::Null;
        }
        let metrics = match self.id {
            "process" => json!({"cpu_time":"ns","resident_memory":"bytes"}),
            "threads" => json!({"thread_cpu_time":"ns"}),
            "macos.vm" => json!({"virtual_memory":"bytes","resident_memory":"bytes",
                "physical_footprint":"bytes","lifetime_peak_footprint":"bytes",
                "page_faults":"count","cow_faults":"count","pageins":"count"}),
            "windows.vm" => json!({"page_faults":"count"}),
            "linux.vm" => {
                json!({"virtual_memory":"bytes","minor_faults":"count","major_faults":"count"})
            }
            "linux.disk" => json!({"disk_in_flight":"requests"}),
            "linux.cgroup" => json!({"usage_usec":"us","user_usec":"us","system_usec":"us",
                "throttled_usec":"us","burst_usec":"us","nr_periods":"count","nr_throttled":"count","nr_bursts":"count"}),
            "python.memory" => {
                return json!({
                    "metrics":{"traced_live":"bytes","gc_duration":"ns","traced_peak":"bytes"},
                    "updates":"traced_live at entry, all three after each collection. no periodic guarantee. use an ordinary recording for exit readings and the final allocation snapshot"
                });
            }
            "hardware" => {
                let mut names = json!({});
                #[cfg(target_os = "linux")]
                {
                    offer["selection"] = json!(
                        "default events shown. preview linux_events to inspect the selected counters"
                    );
                    for event in crate::platforms::events::defaults() {
                        names[event.name] = json!(event.unit());
                    }
                }
                #[cfg(any(target_os = "macos", windows))]
                for event in crate::platforms::counters::events().as_array().unwrap() {
                    names[event["name"].as_str().unwrap()] = json!("count");
                }
                names
            }
            _ => return offer,
        };
        offer["metrics"] = metrics;
        offer["updates"] = json!(
            "on each successful poll when available. interval_ms is requested, delivery may lag"
        );
        offer
    }
    pub fn host_blocker(&self) -> Option<&'static str> {
        #[cfg(target_os = "linux")]
        if self.id == "linux.disk" && !std::path::Path::new("/sys/block").is_dir() {
            return Some("visible sysfs block directory unavailable");
        }
        #[cfg(target_os = "linux")]
        if self.id == "linux.cgroup" && !crate::platforms::cgroup::mounted() {
            return Some("visible cgroup v2 root unavailable");
        }
        #[cfg(target_os = "macos")]
        if self.id == "macos.instruments" && !crate::platforms::instruments::executable().is_file()
        {
            return Some("missing Xcode xctrace executable");
        }
        if self.id == "macos.sample" && !std::path::Path::new("/usr/bin/sample").is_file() {
            return Some("missing /usr/bin/sample");
        }
        if self.id == "macos.nettop" && !std::path::Path::new("/usr/bin/nettop").is_file() {
            return Some("missing /usr/bin/nettop");
        }
        super::gpu::unavailable(self.id)
    }
    pub fn candidate(&self) -> Value {
        let mut item = self.describe();

        let (runtimes, observations, options, time) = match self.id {
            "process" => (
                "*",
                "cpu cpu_time resident_memory memory process",
                "interval_ms",
                "monotonic acquisition window in ns, CPU cumulative ns, resident bytes",
            ),
            "threads" => (
                "*",
                "cpu thread_cpu_time scheduling worker",
                "interval_ms",
                "monotonic snapshots of cumulative thread CPU ns",
            ),
            "hardware" => (
                "*",
                match std::env::consts::OS {
                    "linux" => {
                        "cpu hardware software counter cycles instructions branch cache translation stall clock fault switch migration"
                    }
                    "macos" => "cpu hardware counter cycles instructions",
                    _ => "cpu hardware counter cycles frequency power",
                },
                "interval_ms",
                "periodic cumulative counts, independently scheduled where applicable",
            ),
            "windows.sockets" => (
                "*",
                "network socket tcp udp endpoint",
                "interval_ms",
                "IP Helper snapshots by binding PID, no socket queue or transfer counts",
            ),
            "linux.sockets" => (
                "*",
                "network socket tcp udp descriptor queue retransmission latency transport",
                "interval_ms",
                "procfs socket state, queue gauges and kernel TCP_INFO transport counters",
            ),
            "linux.io" => (
                "*",
                "io file wait syscall thread descriptor",
                "interval_ms",
                "procfs snapshots and cumulative task accounting",
            ),
            "linux.disk" | "macos.disk" => (
                "*",
                "disk io storage device file host",
                "interval_ms",
                "system block driver counters by device, including unrelated activity",
            ),
            "linux.host" => (
                "*",
                "cpu host frequency quota affinity namespace thermal throttling",
                "interval_ms",
                "kernel CPU ticks and cpufreq snapshots in kHz",
            ),
            "linux.cgroup" => (
                "*",
                "cpu cgroup quota throttling memory",
                "interval_ms",
                "group accounting snapshots under cgroup v2",
            ),
            "linux.images" | "windows.images" => (
                "*",
                "code image module mapping build",
                "interval_ms inputs",
                "observed change only, not a load timestamp",
            ),
            "macos.unwind" => (
                "c cpp rust",
                "wall stack sample worker unwind code",
                "interval_ms inputs",
                "thread wall samples with acquisition bounds and temporary thread stops",
            ),
            "linux.unwind" => (
                "*",
                "wall stack sample worker unwind code",
                "interval_ms inputs",
                "thread wall samples with acquisition bounds and temporary thread stops",
            ),
            "linux.perf" => (
                "*",
                "cpu stack sample scheduling switch hardware software counter cycles instructions branch cache translation stall clock fault",
                "interval_ms inputs linux_sample",
                "software clocks, faults or hardware event overflow and kernel timestamps",
            ),
            "linux.wall" => (
                "c cpp rust",
                "wall stack sample",
                "interval_ms inputs",
                "monotonic timer sampling",
            ),
            "linux.calls" => (
                "c cpp",
                "calls stack instrumentation",
                "inputs",
                "instrumented entries, counts",
            ),
            "macos.nettop" => (
                "*",
                "network socket tcp udp bytes latency retransmission",
                "interval_ms",
                "periodic process and connection snapshots, transport bytes and reported RTT",
            ),
            "macos.sockets" => (
                "*",
                "socket network tcp udp queue",
                "interval_ms",
                "process descriptor and queue snapshots in bytes",
            ),
            "linux.vm" => (
                "*",
                "memory process virtual resident_memory shared peak fault mapping host pressure swap proportional",
                "interval_ms",
                "byte gauges, fault counts, stall percentages and cumulative microseconds",
            ),
            "windows.vm" => (
                "*",
                "memory process virtual resident_memory shared commit peak fault mapping host pressure",
                "interval_ms",
                "process bytes, page faults, system pages, physical load percentage",
            ),
            "macos.host" => (
                "*",
                "cpu host system capacity processor thermal power",
                "interval_ms",
                "Mach user, system, idle and nice ticks by logical processor and host",
            ),
            "macos.vm" => (
                "*",
                "memory process virtual resident_memory footprint peak fault mapping host pressure swap",
                "interval_ms",
                "periodic byte gauges and cumulative fault snapshots",
            ),
            "macos.sample" => (
                "*",
                "wall stack sample",
                "inputs",
                "5 ms aggregate stack counts, no sample timestamps",
            ),
            "macos.instruments" => (
                "*",
                "cpu stack sample hardware counter scheduling thread io network file gpu memory fault",
                "instruments instruments_tables preparation_ms",
                "Instruments run clock in ns, nominal sampling weights, separate event durations",
            ),
            "windows.etw" => (
                "*",
                "cpu stack sample scheduling thread process module io network file hardware counter pmc",
                "etw_scope etw_io etw_pmcs inputs",
                "ETW session timestamps and provider events",
            ),
            "sdk" => (
                "*",
                "operation application custom value counter event check",
                "checks",
                "producer clock and receipt time, units per declaration",
            ),
            "pypy.jit" => (
                "pypy",
                "jit compilation code runtime",
                "",
                "monotonic callback times, no execution samples or code retirement events",
            ),
            "python.wall" => (
                "python pypy",
                "wall stack sample worker",
                "interval_ms",
                "wall snapshots of Python frames",
            ),
            "python.cprofile" => (
                "python pypy",
                "calls aggregate caller",
                "",
                "cProfile self and inclusive seconds, no event clock",
            ),
            "python.memory" => (
                "python",
                "allocation memory heap gc",
                "interval_ms",
                "traced bytes and GC callback intervals",
            ),
            "python.calls" => (
                "python pypy",
                "calls function count stack thread",
                "function",
                "timed profile hooks and call counts",
            ),
            "ruby.wall" => (
                "ruby",
                "wall stack sample thread worker",
                "interval_ms",
                "CRuby CLOCK_MONOTONIC per-thread wall snapshots",
            ),
            "ruby.calls" => (
                "ruby",
                "calls function count exception fiber thread",
                "function",
                "TracePoint transitions and call counts",
            ),
            "php.calls" => (
                "php",
                "calls function count memory",
                "function xdebug",
                "Xdebug monitor interval, exact named calls on completion",
            ),
            "go.cpu" => (
                "go",
                "cpu stack sample code",
                "inputs",
                "pprof sample value types, weights and profile interval",
            ),
            "node.memory" => (
                "node",
                "allocation memory heap gc",
                "node_heap_fields interval_ms",
                "heap sampling bytes and GC observations",
            ),
            "node.tasks" => ("node", "async task worker", "", "runtime hook events"),
            "deno.tasks" => ("deno", "async task", "", "runtime hook events"),
            "node.cpu" => (
                "node",
                "cpu stack sample code worker",
                "inputs",
                "V8 sample time deltas in microseconds",
            ),
            "deno.cpu" => (
                "deno",
                "cpu stack sample code worker",
                "inputs",
                "V8 sample time deltas in microseconds",
            ),
            "bun.cpu" => (
                "bun",
                "cpu stack sample code worker",
                "inputs bun_scripts",
                "JavaScriptCore main profile and worker sampling clocks",
            ),
            "hotspot.jfr" => (
                "java",
                "cpu stack sample code thread gc allocation runtime io",
                "jfr_events jfr_tool jfr_metadata",
                "JFR event times, durations and sample populations",
            ),
            "coreclr.eventpipe" => (
                "csharp",
                "cpu stack sample code thread gc runtime task",
                "eventpipe_providers eventpipe_tool inputs",
                "EventPipe events and sample ticks",
            ),
            "chromium.page" => (
                "chromium",
                "browser frame worker timeline cpu sample code",
                "browser_context duration_ms inputs",
                "DevTools V8 samples per selected page, nested frame or dedicated worker lifetime",
            ),
            "chromium.trace" => (
                "chromium",
                "browser timeline worker frame cpu stack network task timer layout style paint compositor presentation memory gc",
                "browser_page browser_script browser_worker browser_frame",
                "trace clock, V8 sample times, resource timings and browser transfer counts",
            ),
            "firefox.profile" => (
                "firefox",
                "browser timeline worker frame stack sample network task timer layout style renderer compositor memory gc",
                "browser_page browser_script browser_worker browser_frame",
                "Gecko process clocks, counted stack samples and network markers per process",
            ),
            "safari.timeline" => (
                "safari",
                "browser timeline worker frame operation calls",
                "browser_page browser_script browser_worker browser_frame browser_instrument browser_wait",
                "Performance entries and optional instrumented function entries",
            ),
            "cuda.events" => (
                "*",
                "gpu cuda kernel transfer allocation queue hardware counter replay",
                "gpu",
                "CUPTI activity timing and per-pass metrics",
            ),
            "metal.compute" => (
                "*",
                "gpu metal compute render queue hardware counter replay",
                "gpu metal_set",
                "paired device and host readings and per-stage counters",
            ),
            _ => ("*", "", "", "source-defined"),
        };
        let list = |v: &str| json!(v.split_whitespace().collect::<Vec<_>>());
        item["runtimes"] = list(runtimes);
        item["observations"] = list(observations);
        item["plan_fields"] = list(options);
        item["launch_instrumentation"] = json!(self.launch_instrumentation());
        if self.launch_instrumentation() {
            item["plan_fields"]
                .as_array_mut()
                .unwrap()
                .push(json!("max_instrumentation"));
        }
        item["timing"] = json!(time);
        item["rolling"] = json!(self.rolling());
        item["monitoring"] = self.monitoring();
        item["live_change"] = json!(self.live_change());
        item["host_blocker"] = json!(self.host_blocker());
        item["access"] = json!("unverified until collection");
        if self.id == "hardware" && cfg!(target_os = "linux") {
            item["plan_fields"] = json!(["interval_ms", "linux_events"]);
        }
        if self.id == "macos.instruments" {
            item["choices"] = json!({"instruments":["time","system","metal","counters"]});
        }
        if self.id == "hotspot.jfr" {
            item["choices"] = json!({
                "jfr_events":{"recorded":"print all recorded events, including custom events. unchanged startup template",
                    "array":"1 to 64 event names or settings. enables the named events and filters the export"},
                "jfr_metadata":"true authorizes one additional jfr metadata invocation on the recording to retain native field definitions"
            });
            item["defaults"]["jfr_events"] = super::runtimes::export::jfr_defaults();
            item["defaults"]["selection"] = json!(
                "export filter with jfr_tool, profile template at startup. explicit name lists also change startup settings"
            );
        }
        if self.id == "coreclr.eventpipe" {
            item["defaults"]["eventpipe_providers"] = super::runtimes::export::clr_defaults();
        }
        if self.id == "node.memory" {
            item["heap_fields"] = json!({
                "provider":"node:v8.getHeapStatistics",
                "availability":"unknown until preparation. discover with node_heap_recording for a historical field list",
                "selection":"node_heap_fields selects named readings from each snapshot. the default preserves the full statistics object and reports used_heap_size",
                "additional_streams":["GC entries","sampled live allocations"],
            });
        }
        if self.id == "windows.etw" {
            item["choices"] = json!({"etw_scope":["system"]});
        }
        item
    }
}

pub(crate) fn select(inventory: &mut Value, args: &Value) -> Result<()> {
    let mut tags = BTreeSet::new();
    let mut runtimes = BTreeSet::new();
    let mut matching = Vec::new();
    let mut alternatives = Vec::new();
    let observation = args
        .get("observation")
        .map(|v| v.as_str().context("expected observation"))
        .transpose()?;
    let runtime = args
        .get("runtime")
        .map(|v| v.as_str().context("expected runtime"))
        .transpose()?;
    let mode = args
        .get("mode")
        .map(|v| v.as_str().context("expected mode"))
        .transpose()?;
    ensure!(
        mode.is_none_or(|m| matches!(m, "attach" | "prepared" | "launch")),
        "expected attach, prepared or launch"
    );
    for item in inventory["sources"]
        .as_array()
        .context("invalid inventory")?
    {
        let supported = |k: &str, id: &str| {
            item[k]
                .as_array()
                .is_some_and(|a| a.iter().any(|s| s == id))
        };
        for value in item["observations"].as_array().unwrap() {
            tags.insert(value.as_str().unwrap().to_owned());
        }
        for value in item["runtimes"].as_array().unwrap() {
            if value != "*" {
                runtimes.insert(value.as_str().unwrap().to_owned());
            }
        }
        if observation.is_some_and(|v| !supported("observations", v))
            || runtime.is_some_and(|v| !supported("runtimes", "*") && !supported("runtimes", v))
            || args
                .get("source")
                .is_some_and(|source| item["id"] != *source)
        {
            continue;
        }
        if mode.is_some_and(|v| !supported("modes", v)) || !item["host_blocker"].is_null() {
            let mut alternative = item.clone();
            alternative["reason"] = item["host_blocker"]
                .as_str()
                .map_or_else(|| json!("different start mode required"), |s| json!(s));
            alternatives.push(alternative);
        } else {
            matching.push(item.clone());
        }
    }
    runtimes.extend(["c", "cpp", "rust"].map(String::from));
    ensure!(
        runtime.is_none_or(|s| runtimes.contains(s)),
        "runtime not in this inventory"
    );
    inventory["observations"] = json!(tags);
    inventory["runtimes"] = json!(runtimes);
    inventory["sources"] = json!(matching);
    inventory["alternatives"] = json!(alternatives);
    Ok(())
}

#[test]
fn each_registered_source_exposes_searchable_observations_and_its_own_admission_rules() {
    let mut ids = BTreeSet::new();
    for provider in super::registered() {
        assert!(ids.insert(provider.id));
        let entry = provider.candidate();
        assert!(
            !entry["observations"].as_array().unwrap().is_empty(),
            "{}",
            provider.id
        );
        assert_eq!(entry["rolling"], provider.rolling());
        assert_eq!(entry["host_blocker"], json!(provider.host_blocker()));
    }
}
