use super::judge;
use crate::needs::{Result, error};
use hunin_core::records::CustomSchemas;
use serde_json::{Value, json};

pub(super) fn validate_outputs(d: &Value, path: &[Value]) -> Result<()> {
    let schemas = d
        .get("schemas")
        .map(CustomSchemas::parse)
        .transpose()
        .map_err(|e| error(path, "schemas", e.to_string()))?
        .unwrap_or_default();
    if d.get("quantities").is_some() || !schemas.is_empty() {
        let outputs = json!({
            "checks": d.get("checks").cloned().unwrap_or_else(|| json!([])),
            "quantities": d.get("quantities").cloned().unwrap_or_else(|| json!({}))
        });
        crate::measurements::validate_outputs(&outputs, &schemas)
            .map_err(|e| error(path, "quantities", e.to_string()))?;
    } else if d.get("checks").is_some() {
        crate::measurements::validate_checks(d, &schemas)
            .map_err(|e| error(path, "checks", e.to_string()))?;
    }
    Ok(())
}

pub(super) fn project(o: &Value, d: &Value, mut c: Value) -> Value {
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
