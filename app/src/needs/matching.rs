mod catalog;
mod project;
mod signals;

use super::{Invalid, Result, error, items};
use project::{project, validate_outputs};
use serde_json::{Value, json};
use signals::{builtins, probe_signals};
use std::collections::BTreeSet;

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
        || (p["target"]["operation"].is_string() && p["target"]["operation"] == d["operation"])
}

pub(crate) fn selector(p: &Value) -> Result<Option<impl Fn(&Value) -> bool>> {
    let observations = items(p)?;
    if p["details"].get("producer").is_some()
        || (!p["target"]["test"].is_string()
            && !p["target"]["operation"].is_string()
            && !observations.iter().any(|(_, o)| o["quantity"].is_string()))
    {
        return Ok(None);
    }
    Ok(Some(move |m: &Value| {
        observations.iter().any(|(_, o)| selected(m, p, o))
    }))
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
