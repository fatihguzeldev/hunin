use super::*;
use hunin_core::records::CustomSchemas;

fn validate_outputs(d: &Value, path: &[Value]) -> Result<()> {
    let schemas = d
        .get("schemas")
        .map(CustomSchemas::parse)
        .transpose()
        .map_err(|e| error(path, "schemas", e.to_string()))?
        .unwrap_or_default();
    if d.get("quantities").is_some() || !schemas.is_empty() {
        let outputs = json!({"checks":d.get("checks").cloned().unwrap_or(json!([])), "quantities":d.get("quantities").cloned().unwrap_or(json!({}))});
        crate::measurements::validate_outputs(&outputs, &schemas)
            .map_err(|e| error(path, "quantities", e.to_string()))?;
    } else if d.get("checks").is_some() {
        crate::measurements::validate_checks(d, &schemas)
            .map_err(|e| error(path, "checks", e.to_string()))?;
    }
    Ok(())
}

fn judge(mut c: Value, reason: Option<&str>, missing: Vec<&str>) -> Value {
    if let Some(reason) = reason {
        if let Some(obj) = c.as_object_mut() {
            obj.remove("missing");
        }
        c["match"] = json!("incompatible");
        c["reason"] = json!(reason);
    } else if !missing.is_empty() {
        c["match"] = json!("unknown");
        c["missing"] = json!(missing);
    } else {
        c["match"] = json!("eligible");
    }
    c
}

fn project(o: &Value, d: &Value, mut c: Value) -> Value {
    let n = o["need"].as_str();
    let r = &o["requirements"];
    let Some(name) = o["quantity"].as_str() else {
        if n.is_none() {
            return judge(c, None, vec![]);
        }
        return judge(c, None, vec!["quantity"]);
    };
    let Some(q) = d["quantities"].get(name) else {
        return judge(c, None, vec!["quantity_definition"]);
    };
    let mut missing = vec![];
    let mut reason = None;
    c["quantity"] = json!(name);
    for k in ["source", "schema", "unit", "population", "boundary"] {
        c[k] = q[k].clone();
    }
    for k in ["population", "boundary"] {
        if o.get(k).is_some_and(|v| *v != q[k]) {
            missing.push(k);
        }
    }
    if r.get("unit").is_some_and(|unit| *unit != q["unit"]) {
        reason = Some("unit_mismatch")
    }
    let evidence = &q["evidence"];
    match n {
        Some("exact_count" | "events") => {
            if n == Some("events") {
                if evidence["kind"] == "occurrence_total" {
                    reason = Some("aggregate_has_no_individual_occurrences")
                } else if evidence["kind"] != "one_per_occurrence" {
                    missing.push("one_per_occurrence")
                }
                if r["order"] == "time" {
                    missing.push("clock")
                }
                if r["order"] == "source" && q["source"] != "probe" {
                    missing.push("source_sequence")
                }
                if let Some(fields) = r["fields"].as_array() {
                    let schema = &d["schemas"][q["schema"].as_str().unwrap_or_default()];
                    let sdk = (q["schema"] == "sdk.event").then(hunin_runtimes::sdk::event_schema);
                    for f in fields {
                        let field = f.as_str().unwrap();
                        let declared = if let Some(sdk) = &sdk {
                            sdk.fields.contains_key(field)
                        } else if !schema.is_null() {
                            schema["$many"].get(field).is_some()
                        } else {
                            missing.push("typed_fields");
                            break;
                        };
                        if !declared {
                            reason = Some("missing_event_field")
                        }
                    }
                }
            } else if q["unit"] != "count" {
                reason = Some("unit_mismatch")
            }
            if n == Some("exact_count") || r["coverage"] == "exhaustive" {
                match evidence["coverage"].as_str() {
                    Some("exhaustive") => {
                        c["evidence"] = evidence.clone();
                    }
                    Some("partial") => reason = Some("partial_coverage"),
                    _ => missing.push("occurrence_coverage"),
                }
            }
        }
        Some("elapsed")
            if q["schema"] == "sdk.event"
                && q["where"]["kind"] == "span"
                && q["unit"] == "ns"
                && q["derive"] == "value" => {}
        Some("elapsed" | "intervals") => missing.push("timing_contract"),
        Some("profile") => missing.push("attribution_contract"),
        Some("snapshot") => missing.push("acquisition_window"),
        Some("delta") => missing.push("ordered_endpoints"),
        _ => {}
    }
    judge(c, reason, missing)
}

fn builtins(p: &Value, o: &Value) -> Vec<Value> {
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
fn probe_signals(p: &Value, o: &Value, driver: &Value) -> Vec<Value> {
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

fn selected(m: &Value, p: &Value, o: &Value) -> bool {
    let d = &m["definition"];
    if let Some(method) = p.get("method") {
        return *method == m["ref"] || *method == d["key"];
    }
    if p["details"].get("producer").is_some() {
        return false;
    }
    let key = &o["quantity"];
    if key
        .as_str()
        .is_some_and(|k| d["quantities"].get(k).is_some())
    {
        return true;
    }
    let matches = |kind: &str, key: &Value| {
        key.is_string()
            && d["selectors"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|s| s["kind"] == kind && s["key"] == *key)
    };
    matches("metric", key)
        || matches("test", &p["target"]["test"])
        || matches("operation", &p["target"]["operation"])
        || p["target"]["operation"] == d["operation"]
}

fn wrong_mode(p: &Value, import: bool) -> bool {
    let t = &p["target"];
    t.get("pid").is_some()
        || t.get("mode")
            .is_some_and(|m| m != if import { "import" } else { "launch" })
}

pub fn plan(p: &Value, methods: &[Value]) -> Result<Value> {
    let d = &p["details"];
    validate_outputs(d, &[json!("details")])?;
    let mut answer = json!({});
    let pinned = p.get("method").is_some();
    let one_off = ["collector", "function", "producer", "schemas", "quantities"]
        .iter()
        .any(|k| d.get(*k).is_some());
    let mut joint: Option<BTreeSet<String>> = None;
    for (key, o) in items(p)? {
        let mut candidates = vec![];
        let mut eligible = BTreeSet::new();
        if !pinned {
            if d.get("collector").is_some() {
                let mut context = p.clone();
                context["kind"] = json!("one_off");
                candidates = probe_signals(&context, o, d);
                if d.get("producer").is_some()
                    && candidates.iter().any(|c| c["match"] == "eligible")
                {
                    eligible.insert("one_off".to_owned());
                }
            } else {
                candidates = builtins(p, o);
            }
            if one_off && (d.get("collector").is_none() || candidates.is_empty()) {
                let mut c = project(
                    o,
                    d,
                    json!({"basis":"project","producer":d["producer"],"binding":"unchecked","readiness":"unchecked"}),
                );
                if wrong_mode(p, false) {
                    c = judge(c, Some("target_mode_mismatch"), vec![])
                }
                if c["match"] == "eligible" && d.get("producer").is_some() {
                    eligible.insert("one_off".to_owned());
                }
                candidates.push(c);
            }
        }
        for m in methods.iter().filter(|m| selected(m, p, o)) {
            let def = &m["definition"];
            let mut options = probe_signals(p, o, &def["driver"]);
            if options.is_empty() {
                options.push(project(o, def, json!({"basis":"project"})));
            }
            for mut c in options {
                c["method"] = def["key"].clone();
                c["ref"] = m["ref"].clone();
                c["binding"] = m.get("binding").cloned().unwrap_or(json!("missing"));
                c["readiness"] = m.get("readiness").cloned().unwrap_or(json!("unchecked"));
                if let Some(case) = p["case"].as_str() {
                    c["case"] = json!(case);
                    if def["cases"].get(case).is_none() {
                        c = judge(c, Some("unknown_case"), vec![])
                    }
                }
                if wrong_mode(p, def["driver"]["kind"] == "import") {
                    c = judge(c, Some("target_mode_mismatch"), vec![]);
                }
                if c["match"] == "eligible" {
                    eligible.insert(m["ref"].to_string());
                }
                candidates.push(c);
            }
        }
        candidates.sort_by_key(|v| {
            v.get("ref")
                .or_else(|| v.get("source"))
                .map(Value::to_string)
        });
        answer[key] = json!({"candidates":candidates});
        if eligible.is_empty() {
            answer[key]["missing"] = json!(["eligible_producer"])
        }
        joint = Some(match joint {
            None => eligible,
            Some(set) => set.intersection(&eligible).cloned().collect(),
        });
    }
    let joint = joint.is_some_and(|set| !set.is_empty());
    let catalog = !one_off
        && !pinned
        && ["need", "quantity", "observations", "trials", "from_run"]
            .iter()
            .all(|k| p.get(*k).is_none());
    let mut reply = json!({"status":if catalog{"complete"}else{"incomplete"},"data":{"observations":answer,"joint":{"eligible":joint},"cost":"unknown"}});
    if !catalog {
        let mut missing = vec![];
        if pinned {
            if p.get("case").is_none() {
                missing.push("case")
            }
            if !joint {
                missing.push("compatible_method")
            }
        } else {
            for k in ["producer", "input"] {
                if d.get(k).is_none() {
                    missing.push(if k == "producer" {
                        "details.producer"
                    } else {
                        "details.input"
                    })
                }
            }
            if !joint && one_off {
                missing.push("compatible_observation")
            }
        }
        if missing.is_empty() {
            missing.push("binding")
        }
        reply["missing"] = json!(missing);
        reply["data"]["proposal"] = p.clone();
        if !joint && p.get("observations").is_some() {
            reply["data"]["joint"]["reason"] = json!(
                "no single selected producer covers all observations. separate runs require approval and lose same-run correlation"
            );
        }
        if !joint {
            let language = match p["runtime"].as_str() {
                Some("python" | "pypy") => Some("python"),
                Some("node" | "bun" | "deno") => Some("javascript"),
                Some("dotnet") => Some("csharp"),
                Some(name @ ("java" | "php" | "ruby")) => Some(name),
                _ => None,
            };
            let args=language.map_or_else(||json!({}),|language|json!({"language":language,"runtime":p["runtime"],"topic":if d.get("schemas").is_some(){"records"}else{"quickstart"}}));
            reply["next"] = json!({"name":"hunin_guide","arguments":args})
        }
    }
    Ok(reply)
}

/// direct submission must prove every constraint on the same producer.
/// `method` is the exact definition resolved by the authorized host.
pub fn check(intent: &Value, method: Option<&Value>) -> Result<()> {
    let d = method.unwrap_or(intent);
    if wrong_mode(
        intent,
        d["driver"]["kind"] == "import" || intent["kind"] == "import",
    ) {
        return Err(error(
            &[],
            "target",
            "selected producer does not support this target mode",
        ));
    }
    validate_outputs(d, &[])?;
    for (i, (_, o)) in items(intent)?.into_iter().enumerate() {
        let c = project(o, d, json!({}));
        if c["match"] == "eligible" {
            continue;
        }
        let driver = method.map_or(intent, |m| &m["driver"]);
        let signals = probe_signals(intent, o, driver);
        if !signals.iter().any(|s| s["match"] == "eligible") {
            let c = signals
                .iter()
                .find(|s| s["match"] == "incompatible")
                .unwrap_or(&c);
            let field = if intent.get("observations").is_some() {
                vec![json!("observations"), json!(i)]
            } else {
                vec![json!(if o.get("need").is_some() {
                    "need"
                } else {
                    "quantity"
                })]
            };
            return Err(Invalid {
                field,
                message: format!(
                    "observation {} ({})",
                    c["match"],
                    c.get("reason").unwrap_or(&c["missing"])
                ),
            });
        }
    }
    Ok(())
}
