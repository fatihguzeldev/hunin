use serde_json::{Value, json};

/// keep the outcome of each request separate from workload success. a
/// delivery gap for one output cannot invalidate a complete peer stream.
pub(in crate::sidecar) fn coverage(answer: &mut Value, intent: &Value) {
    let items = intent["observations"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(intent));
    let data = &answer["data"];
    let outputs = &answer["checks"]["outputs"];
    let quality = &data["evidence_quality"];
    let mut results = json!({});
    for item in items {
        let key = item["key"].as_str().unwrap_or("result");
        let quantity = item["quantity"]
            .as_str()
            .and_then(|q| outputs["quantities"].get(q));
        let need = item["need"].as_str();
        let source = data.get("collection_source").or_else(|| data.get("source"));
        if let Some(q) = quantity {
            let result = &q["result"];
            results[key] = json!({"quantity":item["quantity"],"coverage":result["coverage"],"value":result["value"],"reason":result["reason"]});
        } else if let Some(need) = need {
            let available = match need {
                "snapshot" | "delta" if intent["kind"] == "observe" => {
                    data["series_count"].as_u64().unwrap_or_default()
                        >= if need == "delta" { 2 } else { 1 }
                }
                "snapshot" | "delta" => {
                    data["resource_sources"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty())
                        && (need == "snapshot" || data["cpu_ns"].is_string())
                }
                "elapsed" => data.get("elapsed_ns").is_some_and(|v| !v.is_null()),
                "exact_count" => {
                    item.get("quantity").is_none()
                        && source.is_some_and(Value::is_string)
                        && data["collection_complete"] == true
                        && quality["schema"] == "php.monitor"
                        && quality["function"].is_string()
                        && quality["function"] == intent["function"]
                        && matches!(
                            quality["status"].as_str(),
                            Some("target_observed" | "target_not_observed")
                        )
                        && quality["matches"].is_u64()
                }
                "profile" | "events" | "intervals" => {
                    source.is_some_and(Value::is_string)
                        && data["collection_complete"] == true
                        && !matches!(
                            quality["status"].as_str(),
                            Some("empty" | "partial" | "not_profiled" | "target_not_observed")
                        )
                }
                _ => false,
            };
            results[key] = json!({"need":need,"coverage":if available{"observed"}else{"unknown"},"source":if matches!(need,"snapshot"|"delta")&&intent["kind"]!="observe"{&data["resource_sources"]}else{source.unwrap_or(&Value::Null)}});
            if available && need == "elapsed" {
                results[key]["value"] = data["elapsed_ns"].clone();
                results[key]["unit"] = json!("ns");
                results[key]["scope"] = data["elapsed_scope"].clone();
            }
            if available && need == "exact_count" {
                results[key]["value"] = quality["matches"].clone();
                results[key]["function"] = quality["function"].clone();
            }
        } else if item.get("quantity").is_some() {
            results[key] = json!({"quantity":item["quantity"],"coverage":"unknown"});
        }
    }
    if results != json!({}) {
        answer["observations"] = results
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_requires_a_workload_interval_even_when_the_controller_completed() {
        let mut answer = json!({"data":{"controller_elapsed_ns":"200","elapsed_scope":"page run","elapsed_ns":null}});
        let intent = json!({"need":"elapsed"});
        coverage(&mut answer, &intent);
        assert_eq!(answer["observations"]["result"]["coverage"], "unknown");
        answer["data"]["elapsed_ns"] = json!("0");
        coverage(&mut answer, &intent);
        let result = &answer["observations"]["result"];
        assert_eq!(result["coverage"], "observed");
        assert_eq!(result["value"], "0");
        assert_eq!(result["unit"], "ns");
        assert_eq!(result["scope"], "page run");
    }

    #[test]
    fn only_a_complete_monitor_can_report_the_named_total_including_zero() {
        let intent = json!({"function":"fold","need":"exact_count"});
        for (status, total) in [("target_observed", 13), ("target_not_observed", 0)] {
            let mut answer = json!({"data":{"collection_source":"code","collection_complete":true,
                "evidence_quality":{"schema":"php.monitor","function":"fold","status":status,"matches":total}}});
            coverage(&mut answer, &intent);
            assert_eq!(answer["observations"]["result"]["value"], total);
            for (field, bad) in [
                ("schema", "v8.sample"),
                ("function", "other"),
                ("status", "empty"),
                ("status", "partial"),
            ] {
                let mut invalid = answer.clone();
                invalid["data"]["evidence_quality"][field] = json!(bad);
                coverage(&mut invalid, &intent);
                assert_eq!(invalid["observations"]["result"]["coverage"], "unknown");
                assert!(invalid["observations"]["result"].get("value").is_none());
            }
            answer["data"]["collection_complete"] = json!(false);
            coverage(&mut answer, &intent);
            assert_eq!(answer["observations"]["result"]["coverage"], "unknown");
        }
    }

    #[test]
    fn completing_a_capture_does_not_prove_a_profile_observed_the_target() {
        for status in ["empty", "partial", "target_not_observed", "not_profiled"] {
            let mut answer = json!({"data":{"collection_source":"code","collection_complete":true,"evidence_quality":{"status":status}}});
            coverage(&mut answer, &json!({"need":"profile"}));
            assert_eq!(answer["observations"]["result"]["coverage"], "unknown");
        }
    }
}
