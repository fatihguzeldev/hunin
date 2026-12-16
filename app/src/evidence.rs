//! Count observations before publication, never by scanning a live store on retry.
use crate::backend::{Backend, Extracted};
use hunin_core::records::Record;
use hunin_runtimes::{RuntimeKind, sdk};
use serde_json::{Value, json};

pub(crate) fn summarize(
    backend: &Backend,
    data: &Extracted,
    function: Option<&str>,
) -> Option<Value> {
    use RuntimeKind::*;
    let (method, schema, unit, scope) = match backend {
        Backend::Runtime(runtime) => match runtime.kind {
            Node | Bun | Deno => (
                "cpu",
                "v8.sample",
                "samples",
                "sampled leaf, including runtime and setup",
            ),
            CPython | PyPy => (
                "calls",
                "python.cprofile-function",
                "calls",
                "cProfile, profiled thread only, includes helper calls",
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
                "Xdebug self-cost entries, including setup, not call counts",
            ),
            HotSpot => ("jfr", "jfr.sample", "samples", "JFR execution sample leaf"),
            Go => (
                "pprof",
                "pprof.sample",
                "aggregate_rows",
                "pprof leaf rows, not sample weights or invocation counts",
            ),
            CoreCLR => return None,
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
                return Some(json!({"collector":"metrics","status":"not_profiled"}));
            }
        },
        Backend::Browser(_) => {
            return Some(
                json!({"collector":"browser","status":"inspect_streams","streams":data.streams.len()}),
            );
        }
        Backend::Native(_) => return None,
    };
    let mut summary = count(&data.records, schema, function);
    summary["collector"] = json!(method);
    summary["unit"] = json!(unit);
    summary["scope"] = json!(scope);
    summary["schema"] = json!(schema);
    if let Some(wall) = data.metadata.get("wall") {
        summary["wall"] = wall.clone();
    }
    if schema == "ruby.event"
        && let Some(trace) = data.records.iter().rev().find(|r| r.schema == "ruby.trace")
    {
        summary["lost"] = trace.payload["lost_events"].clone();
    }
    if !data.capture_complete {
        summary["status"] = json!("partial");
    }
    Some(summary)
}

fn count(records: &[Record], schema: &str, function: Option<&str>) -> Value {
    let mut observed = 0u128;
    let mut hits = 0u128;
    let mut unresolved = 0u128;
    for row in records.iter().filter(|r| r.schema == schema) {
        let n = match schema {
            "wall.stack" => row.payload["count"].as_u64().unwrap_or_default(),
            "python.cprofile-function" | "php.monitor" => {
                row.payload["calls"].as_u64().unwrap_or_default()
            }
            "ruby.event" if row.payload["event"] != "call" => continue,
            _ => 1,
        } as u128;
        observed += n;
        if row.function.as_deref().is_none_or(str::is_empty) {
            unresolved += n;
        }
        if let Some(name) = function {
            // Count a recursive name at most once per thread snapshot.
            let found = if schema == "wall.stack" {
                row.payload["frames"]
                    .as_array()
                    .is_some_and(|frames| frames.iter().any(|frame| frame["function"] == name))
            } else {
                row.function.as_deref() == Some(name)
            };
            if found {
                hits += n;
            }
        }
    }
    let status = if observed == 0 && schema != "php.monitor" {
        "empty"
    } else if function.is_none() {
        "unassessed"
    } else if hits == 0 {
        "target_not_observed"
    } else {
        "target_observed"
    };
    // Counts may exceed u64 for a malformed aggregate. Never wrap or panic.
    let number = |n: u128| u64::try_from(n).map_or_else(|_| json!(n.to_string()), |v| json!(v));
    let mut result =
        json!({"status":status,"observed":number(observed),"unnamed":number(unresolved)});
    if let Some(function) = function {
        result["function"] = json!(function);
        result["matches"] = number(hits);
    }
    result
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
    fn zero_calls_is_a_valid_monitor_result() {
        let rows = [item("php.monitor", "fold", json!({"calls":0}))];
        let result = count(&rows, "php.monitor", Some("fold"));
        assert_eq!(result["status"], "target_not_observed");
        assert_eq!(result["matches"], 0);
    }
}
