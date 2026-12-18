use super::judge;
use serde_json::{Value, json};

pub(super) fn builtins(p: &Value, o: &Value) -> Vec<Value> {
    let mut out = vec![];
    let t = &p["target"];
    let mode = if t.get("pid").is_some() {
        "attach"
    } else {
        t["mode"].as_str().unwrap_or("launch")
    };
    let n = o["need"].as_str();
    let req = &o["requirements"];
    if !matches!(mode, "launch" | "observe" | "attach") {
        return out;
    }
    let mut add = |signal: &str,
                   source: &str,
                   unit: &str,
                   basis: &str,
                   groups: &[&str],
                   limit: &str| {
        let sampled = basis.ends_with("_samples");
        if n.is_some_and(|v| v != signal) && !(sampled && n == Some("exact_count")) {
            return;
        }
        let mut reason = None;
        let mut missing = vec![];
        let mut candidate = json!({"source":source,"basis":"adapter","need":signal,"mode":mode,"readiness":"unchecked","binding":"unchecked","limit":limit,"unit":unit});
        if matches!(signal, "events" | "intervals") {
            let (fields, clock) = if source == "node.http.request" {
                // requests.cjs supplies one local clock per request and a
                // unique dispatch id. only closed calls supply intervals.
                candidate["path"] = json!(["calls"]);
                candidate["identity"] = json!(["request.id", "call.id"]);
                (
                    json!([
                        "id",
                        "at_ms",
                        "driver",
                        "operation",
                        "end_ms",
                        "completion",
                        "site",
                        "continued_from",
                        "resumed_via"
                    ]),
                    "request-relative performance.now()",
                )
            } else {
                let (schemas, clock) = if source == "ruby.event" {
                    (hunin_runtimes::ruby::schemas(), "ruby-monotonic")
                } else {
                    (hunin_runtimes::clr::schemas(), "eventpipe.relative-ns")
                };
                let Some(s) = schemas.into_iter().find(|s| s.name == source) else {
                    return;
                };
                (json!(s.fields.keys().collect::<Vec<_>>()), clock)
            };
            if req["fields"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|v| !fields.as_array().unwrap().contains(v))
            {
                reason = Some("missing_event_field")
            }
            if req["coverage"] == "exhaustive" {
                missing.push("occurrence_coverage")
            }
            candidate["fields"] = fields;
            candidate["clock"] = json!(clock);
            candidate["coverage"] = json!("observed");
        }
        if source == "php.monitor" && p.get("function").is_none() {
            missing.push("function")
        }
        if sampled && n == Some("exact_count") {
            reason = Some("sampling_can_miss_occurrences")
        } else {
            if o.get("quantity").is_some() {
                missing.push("quantity_mapping")
            }
            for k in ["population", "boundary"] {
                if o.get(k).is_some() {
                    missing.push(k)
                }
            }
            if req.get("unit").is_some_and(|v| *v != unit) {
                reason = Some("unit_mismatch")
            }
            if signal == "delta" {
                candidate["kind"] = json!("counter");
                if req["kind"] == "gauge" {
                    reason = Some("kind_mismatch")
                }
            }
            if signal == "profile" {
                candidate["profile_basis"] = json!(basis);
                candidate["group_by"] = json!(groups);
                if req.get("basis").is_some_and(|v| *v != basis) {
                    reason = Some("basis_mismatch")
                }
                if req["group_by"]
                    .as_str()
                    .is_some_and(|s| !groups.contains(&s))
                {
                    reason = Some("unsupported_group")
                }
            }
        }
        out.push(judge(candidate, reason, missing));
    };
    add(
        "snapshot",
        "platform.process_resources",
        "bytes",
        "",
        &[],
        "resident memory observed in an acquisition window, excluding children",
    );
    add(
        "delta",
        "platform.process_resources",
        "ns",
        "",
        &[],
        "same process instance, user and system CPU, excluding children",
    );
    if mode != "attach" && mode != "observe" {
        add(
            "elapsed",
            "launch.timer",
            "ns",
            "",
            &[],
            "release through completion acknowledgment, includes producer drain",
        );
        if p["runtime"] == "node" {
            for signal in ["events", "intervals"] {
                add(
                    signal,
                    "node.http.request",
                    "ms",
                    "",
                    &[],
                    "requires prepared request instrumentation. pg and ioredis dispatches within one request, overlapping times unresolved. inspect dropped calls and missing completions",
                )
            }
        }
        if p["runtime"] == "dotnet" {
            add(
                "events",
                "eventpipe.event",
                "events",
                "",
                &[],
                "recorded EventPipe events and thread ids, inspect loss and disabled providers",
            );
        }
        let functions = &["function", "stack", "location"];
        match p["runtime"].as_str() {
            Some("node" | "deno" | "bun") => add(
                "profile",
                "v8.sample",
                "samples",
                "cpu_samples",
                functions,
                "setup frames, unresolved locations and short calls may affect samples",
            ),
            Some("python" | "pypy" | "ruby") => {
                add(
                    "profile",
                    "wall.stack",
                    "observations",
                    "wall_samples",
                    &["function", "stack", "location"],
                    "includes sleeping threads",
                );
                if p["runtime"] == "ruby" {
                    add(
                        "events",
                        "ruby.event",
                        "events",
                        "",
                        &[],
                        "TracePoint callback order, buffered VM events only",
                    );
                } else {
                    for (basis, unit) in [("elapsed", "seconds"), ("calls", "calls")] {
                        add(
                            "profile",
                            "python.cprofile-function",
                            unit,
                            basis,
                            &["function"],
                            "thread coverage unknown, no per-call timeline",
                        );
                    }
                }
            }
            Some("php") => {
                for (basis, unit) in [("elapsed", "10ns"), ("allocations", "bytes")] {
                    add(
                        "profile",
                        "xdebug.cost",
                        unit,
                        basis,
                        &["function", "location"],
                        "exclusive costs, Xdebug instrumentation changes timing",
                    );
                }
                add(
                    "exact_count",
                    "php.monitor",
                    "count",
                    "",
                    &[],
                    "one case-sensitive monitored function during run(h), requires successful completion and no loss",
                );
            }
            Some("java") => add(
                "profile",
                "jfr.sample",
                "samples",
                "cpu_samples",
                functions,
                "inspect truncation before attributing samples",
            ),
            Some("dotnet") => add(
                "profile",
                "eventpipe.stack",
                "samples",
                "thread_samples",
                functions,
                "no scheduler-confirmed CPU ownership",
            ),
            Some("go") => add(
                "profile",
                "pprof.sample",
                "samples",
                "cpu_samples",
                functions,
                "confirm actual sample type and weights",
            ),
            Some("native" | "c" | "cpp" | "rust") => add(
                "profile",
                "native.sample",
                "samples",
                "cpu_samples",
                functions,
                "platform permissions and symbol mapping required",
            ),
            _ => {}
        }
    }
    out
}

// a selected probe is narrower than the runtime catalog. its approved
// collector must be capable of the actual signal in the same invocation.
pub(super) fn probe_signals(p: &Value, o: &Value, driver: &Value) -> Vec<Value> {
    if o.get("quantity").is_some() || o.get("need").is_none() {
        return vec![];
    }
    let Some(collector) = driver["collector"].as_str() else {
        return vec![];
    };
    let (runtime, signal) = match collector {
        "cpu" => ("node", "v8.sample"),
        "calls" => ("python", "python.cprofile-function"),
        "wall" => ("python", "wall.stack"),
        "events" => ("ruby", "ruby.event"),
        "costs" => ("php", "xdebug.cost"),
        "monitor" => ("php", "php.monitor"),
        "metrics" => ("", ""),
        _ => return vec![],
    };
    let mut context =
        json!({"runtime":p.get("runtime").cloned().unwrap_or(json!(runtime)),"target":p["target"]});
    if let Some(f) = driver.get("function") {
        context["function"] = f.clone()
    }
    if context["target"].get("pid").is_some()
        || context["target"].get("mode").is_some_and(|m| m != "launch")
    {
        return vec![];
    }
    if collector == "cpu" && context["runtime"] != "node" {
        return vec![];
    }
    let mut question = o.clone();
    // a single one-off records the approved launch boundary on its
    // envelope. per-item scope still needs an explicit matching declaration.
    if p["kind"] == "one_off" && p.get("observations").is_none() {
        question.as_object_mut().unwrap().remove("boundary");
    }
    builtins(&context, &question)
        .into_iter()
        .filter(|c| {
            c["source"] == signal
                || matches!(
                    c["source"].as_str(),
                    Some("launch.timer" | "platform.process_resources")
                )
        })
        .collect()
}
