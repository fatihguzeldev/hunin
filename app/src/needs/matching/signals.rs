use super::{
    catalog::{self, Signal},
    judge,
};
use serde_json::{Value, json};

pub(super) fn builtins(p: &Value, o: &Value) -> Vec<Value> {
    let t = &p["target"];
    let mode = if t.get("pid").is_some() {
        "attach"
    } else {
        t["mode"].as_str().unwrap_or("launch")
    };
    catalog::signals(mode, p["runtime"].as_str())
        .filter_map(|signal| assess(signal, mode, p, o))
        .collect()
}

fn assess(signal: &Signal, mode: &str, p: &Value, o: &Value) -> Option<Value> {
    let Signal {
        need: signal,
        source,
        unit,
        basis,
        groups,
        limit,
    } = *signal;
    let n = o["need"].as_str();
    let req = &o["requirements"];
    let sampled = basis.ends_with("_samples");
    if n.is_some_and(|v| v != signal) && !(sampled && n == Some("exact_count")) {
        return None;
    }
    let mut reason = None;
    let mut missing = vec![];
    let mut candidate = json!({
        "source": source, "basis": "adapter", "need": signal, "mode": mode,
        "readiness": "unchecked", "binding": "unchecked", "limit": limit, "unit": unit
    });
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
            let s = schemas.into_iter().find(|s| s.name == source)?;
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
    Some(judge(candidate, reason, missing))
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
