//! count observations before publication, never by scanning a live store on retry.
use super::backend::{Backend, Extracted};
use hunin_core::records::Record;
use hunin_runtimes::{RuntimeKind, browser::BrowserKind, sdk};
use serde_json::{Value, json};

pub(crate) fn summarize(
    backend: &Backend,
    data: &mut Extracted,
    function: Option<&str>,
    stop: &Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<Option<Value>, crate::Error> {
    use RuntimeKind::*;
    let (method, schema, unit, scope) = match backend {
        Backend::Runtime(runtime) => match runtime.kind {
            Node | Bun | Deno => (
                "cpu",
                "v8.sample",
                "samples",
                "sampled leaves during workload execution, including runtime and idle samples",
            ),
            CPython | PyPy => (
                "calls",
                "python.cprofile-function",
                "calls",
                "cProfile, thread coverage unknown, includes helper calls",
            ),
            CRuby => (
                "events",
                "ruby.event",
                "call_events",
                "Ruby call events only, excludes native methods",
            ),
            PHP => (
                "costs",
                "xdebug.cost",
                "cost_rows",
                "xdebug self-cost entries between workload markers, excluding request setup and teardown",
            ),
            HotSpot => ("jfr", "jfr.sample", "samples", "JFR execution sample leaf"),
            Go => (
                "pprof",
                "pprof.sample",
                "aggregate_rows",
                "pprof leaf rows, not sample weights or invocation counts",
            ),
            CoreCLR => (
                "eventpipe",
                "eventpipe.event",
                "samples",
                "eventpipe thread samples with stacks during work, including blocked threads",
            ),
        },
        Backend::Probe(probe) => match probe.observation() {
            sdk::Observation::Wall => ("wall", "wall.stack", "thread_snapshots", sdk::wall::SCOPE),
            sdk::Observation::Monitor => (
                "monitor",
                "php.monitor",
                "calls",
                "selected PHP name during run(), no time or allocation attribution",
            ),
            sdk::Observation::Metrics => {
                return Ok(Some(json!({"collector":"metrics","status":"not_profiled"})));
            }
        },
        Backend::Browser(browser) => match browser.kind {
            BrowserKind::Chromium => (
                "browser",
                "v8.sample",
                "samples",
                "sampled leaves across recorded chromium targets, may include profiler control and transport",
            ),
            BrowserKind::Firefox => (
                "browser",
                "gecko.table-row",
                "samples",
                "first named frame per firefox sample across recorded processes, may include other windows and profiler control",
            ),
            #[cfg(target_os = "macos")]
            BrowserKind::Safari => (
                "browser",
                "safari.call",
                "events",
                "entry and exit events in transformed Safari scripts",
            ),
        },
        Backend::Native(_) => return Ok(None),
    };
    let loss = match schema {
        "ruby.event" => Some(("ruby.trace", "lost_events")),
        "jfr.sample" => Some(("jfr.recording", "lost_samples")),
        "eventpipe.event" => Some(("eventpipe.profile", "events_lost")),
        _ => None,
    };
    let mut lost = None;
    let mut counter = Counter::default();
    let mut visit = |spill: Option<&mut hunin_core::records::Spool>,
                     tail: &[Record]|
     -> Result<(), crate::Error> {
        let mut observe = |row: &Record| {
            if let Some((header, field)) = loss
                && row.schema == header
            {
                lost = Some(row.payload[field].clone());
            }
            counter.add(row, schema, function);
        };
        if let Some(file) = spill {
            file.try_visit(|row, _| {
                super::check_cancelled(stop)?;
                observe(&row);
                Ok::<_, crate::Error>(())
            })?;
        }
        for row in tail {
            observe(row);
        }
        Ok(())
    };
    if method == "browser" {
        for stream in &mut data.streams {
            visit(stream.extraction.spill.as_mut(), &stream.extraction.records)?;
        }
    } else {
        visit(data.spill.as_mut(), &data.records)?;
    }
    let mut summary = counter.summary(schema, function);
    if method == "browser" {
        summary["streams"] = json!(data.streams.len());
    }
    if let Some(n) = lost {
        summary["lost"] = n;
    }
    summary["collector"] = json!(method);
    summary["unit"] = json!(unit);
    summary["scope"] = json!(scope);
    summary["schema"] = json!(schema);
    if let Some(wall) = data.metadata.get("wall") {
        summary["wall"] = wall.clone();
    }
    if let Some(resolution) = data.metadata.get("callee_resolution") {
        summary["callee_resolution"] = resolution.clone();
    }
    if !data.capture_complete || data.streams.iter().any(|s| !s.extraction.capture_complete) {
        summary["status"] = json!("partial");
    }
    Ok(Some(summary))
}

#[cfg(test)]
fn count<'a>(
    records: impl IntoIterator<Item = &'a Record>,
    schema: &str,
    function: Option<&str>,
) -> Value {
    let mut c = Counter::default();
    for r in records {
        c.add(r, schema, function);
    }
    c.summary(schema, function)
}

#[derive(Default)]
struct Counter {
    monitor_total: bool,
    observed: u128,
    hits: u128,
    unresolved: u128,
    truncated: usize,
}
impl Counter {
    fn add(&mut self, row: &Record, schema: &str, function: Option<&str>) {
        if row.schema != schema || !hunin_runtimes::in_work_profile(row) {
            return;
        }
        let n = match schema {
            "wall.stack" => row.payload["count"].as_u64().unwrap_or_default(),
            "python.cprofile-function" | "php.monitor" => {
                row.payload["calls"].as_u64().unwrap_or_default()
            }
            "gecko.table-row" if row.payload["table"] != "samples" => return,
            "jfr.sample" if row.payload["truncated"] == true => {
                self.truncated += 1;
                1
            }
            "ruby.event" if row.payload["event"] != "call" => return,
            _ => 1,
        } as u128;
        if schema == "php.monitor" && row.function.as_deref() == function {
            self.monitor_total = row.payload["calls"].is_u64();
        }
        self.observed += n;
        if row.function.as_deref().is_none_or(str::is_empty) {
            self.unresolved += n;
        }
        if let Some(name) = function {
            // count a recursive name at most once per thread snapshot.
            let found = if schema == "wall.stack" {
                row.payload["frames"]
                    .as_array()
                    .is_some_and(|frames| frames.iter().any(|frame| frame["function"] == name))
            } else {
                row.function.as_deref() == Some(name)
            };
            if found {
                self.hits += n;
            }
        }
    }
    fn summary(self, schema: &str, function: Option<&str>) -> Value {
        let Self {
            monitor_total,
            observed,
            hits,
            unresolved,
            truncated,
        } = self;
        let status = if observed == 0 && !monitor_total {
            "empty"
        } else if function.is_none() {
            "unassessed"
        } else if hits == 0 {
            "target_not_observed"
        } else {
            "target_observed"
        };
        // counts may exceed u64 for a malformed aggregate. never wrap or panic.
        let number = |n: u128| u64::try_from(n).map_or_else(|_| json!(n.to_string()), |v| json!(v));
        let mut result =
            json!({"status":status,"observed":number(observed),"unnamed":number(unresolved)});
        if schema == "jfr.sample" {
            result["truncated"] = json!(truncated);
        }
        if let Some(function) = function {
            result["function"] = json!(function);
            result["matches"] = number(hits);
        }
        result
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn item(schema: &str, name: &str, payload: Value) -> Record {
        Record {
            id: "1".into(),
            schema: schema.into(),
            schema_version: 1,
            subject: "target".into(),
            time: None,
            function: Some(name.into()),
            location: None,
            operation: None,
            payload,
        }
    }

    #[test]
    fn profile_coverage_uses_the_same_work_boundaries_as_function_rankings() {
        let events = [
            item(
                "eventpipe.event",
                "fold",
                json!({"during_work":false,"provider":"Microsoft-DotNETCore-SampleProfiler","stack":1}),
            ),
            item(
                "eventpipe.event",
                "fold",
                json!({"during_work":true,"provider":"Microsoft-Windows-DotNETRuntime","stack":2}),
            ),
            item(
                "eventpipe.event",
                "fold",
                json!({"during_work":true,"provider":"Microsoft-DotNETCore-SampleProfiler","stack":null}),
            ),
            item(
                "eventpipe.event",
                "fold",
                json!({"during_work":true,"provider":"Microsoft-DotNETCore-SampleProfiler","stack":3}),
            ),
        ];
        assert_eq!(
            count(&events[..3], "eventpipe.event", Some("fold"))["status"],
            "empty"
        );
        assert_eq!(
            count(&events, "eventpipe.event", Some("fold"))["matches"],
            1
        );
        let costs =
            [false, true].map(|during| item("xdebug.cost", "fgets", json!({"during_work":during})));
        assert_eq!(count(&costs, "xdebug.cost", Some("fgets"))["matches"], 1);
    }

    #[test]
    fn a_function_definition_is_not_an_execution_sample() {
        let mut rows = vec![item("v8.node", "fold", json!({"hitCount":0}))];
        assert_eq!(count(&rows, "v8.sample", Some("fold"))["status"], "empty");
        rows.push(item("v8.sample", "other", json!({})));
        assert_eq!(
            count(&rows, "v8.sample", Some("fold"))["status"],
            "target_not_observed"
        );
        assert_eq!(count(&rows, "v8.sample", None)["status"], "unassessed");
    }

    #[test]
    fn stack_hits_include_callers_but_count_recursive_snapshots_once() {
        let rows = [item(
            "wall.stack",
            "sleep",
            json!({"count":3,"frames":[{"function":"sleep"},{"function":"fold"},{"function":"fold"}]}),
        )];
        let result = count(&rows, "wall.stack", Some("fold"));
        assert_eq!(result["matches"], 3);
        assert_eq!(result["observed"], 3);
    }

    #[test]
    fn firefox_only_counts_sample_rows_across_streams() {
        let tables = [item(
            "gecko.table-row",
            "fold",
            json!({"table":"frameTable"}),
        )];
        let samples = [item("gecko.table-row", "other", json!({"table":"samples"}))];
        let result = count(
            tables.iter().chain(&samples),
            "gecko.table-row",
            Some("fold"),
        );
        assert_eq!(result["observed"], 1);
        assert_eq!(result["matches"], 0);
    }

    #[test]
    fn zero_calls_is_a_valid_monitor_result() {
        let rows = [item("php.monitor", "fold", json!({"calls":0}))];
        assert_eq!(count(&[], "php.monitor", Some("fold"))["status"], "empty");
        let result = count(&rows, "php.monitor", Some("fold"));
        assert_eq!(result["status"], "target_not_observed");
        assert_eq!(result["matches"], 0);
    }
}
