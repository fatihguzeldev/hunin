//! A lost optional contribution may only subtract its own effects. A source
//! that was unavailable at review must not become active behind the caller.
use serde_json::Value;

pub fn honors_preview(before: &Value, current: &Value) -> bool {
    if before == current {
        return true;
    }
    let mut allowed = before.clone();
    let (Some(old), Some(new)) = (
        allowed.get_mut("sources").and_then(Value::as_array_mut),
        current["sources"].as_array(),
    ) else {
        return false;
    };
    if old.len() != new.len() {
        return false;
    }
    let mut dropped = Vec::new();
    for (prior, now) in old.iter_mut().zip(new) {
        if prior == now {
            continue;
        }
        if prior["id"] != now["id"]
            || prior["required"] != false
            || now["required"] != false
            || now["available"] != false
            || !prior["available"].is_boolean()
        {
            return false;
        }
        match now["id"].as_str() {
            Some("php.calls") => dropped.push("xdebug"),
            Some("macos.instruments") => dropped.push("xctrace"),
            Some("hotspot.jfr" | "coreclr.eventpipe") if prior.get("conversion").is_some() => {
                dropped.push("conversion")
            }
            _ => {}
        }
        *prior = now.clone();
    }
    if let Some(binding) = allowed.get_mut("binding").and_then(Value::as_object_mut) {
        for key in dropped {
            if current["binding"].get(key).is_none() {
                binding.remove(key);
            }
        }
    }
    allowed == *current
}

#[test]
fn dispatch_cannot_add_a_contribution_or_switch_a_helper() {
    use serde_json::json;
    let granted = json!({"binding":{"program":"a","conversion":"reviewed"},
        "sources":[{"id":"hotspot.jfr","required":false,"available":true,"conversion":"reviewed"}]});
    let omitted = json!({"binding":{"program":"a"},
        "sources":[{"id":"hotspot.jfr","required":false,"available":false,"reason":"missing"}]});
    assert!(honors_preview(&granted, &omitted));
    assert!(!honors_preview(&omitted, &granted));
    let mut changed = omitted.clone();
    changed["binding"]["program"] = json!("b");
    assert!(!honors_preview(&granted, &changed));
    let mut changed = granted.clone();
    changed["binding"]["conversion"] = json!("replaced");
    assert!(!honors_preview(&granted, &changed));
    for bad in [json!(false), json!(0), Value::Null] {
        assert!(!honors_preview(&bad, &omitted));
    }
}
