//! Keep a provider's field dictionary with its own startup and readings.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn field(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|key| {
            !key.is_empty()
                && key.len() <= 128
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        .context("expected native V8 heap field")
}

pub(crate) fn selection(plan: &Value, offer: &mut Value) -> Result<()> {
    let selected = plan
        .get("node_heap_fields")
        .cloned()
        .unwrap_or_else(|| json!(["used_heap_size"]));
    let names = selected
        .as_array()
        .filter(|v| (1..=128).contains(&v.len()))
        .context("expected 1 to 128 node_heap_fields")?;
    let mut seen = BTreeSet::new();
    for name in names {
        ensure!(seen.insert(field(name)?), "duplicate V8 heap field");
    }
    offer["node_heap_fields"] = selected;
    offer["full_heap_statistics"] = json!(plan.get("node_heap_fields").is_none());
    offer["field_check"] = json!(
        "V8 enumeration on the main isolate before work. field access remains unknown until preparation"
    );
    Ok(())
}

pub(crate) fn inventory(offer: &Value, row: &Value) -> Result<Value> {
    let data = &row["inventory"];
    ensure!(
        row["kind"] == "event"
            && row["sequence"] == 1
            && data["provider"] == "node:v8.getHeapStatistics"
            && data["selected"] == offer["node_heap_fields"]
            && ["node", "v8", "executable"].into_iter().all(|key| data[key]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 4096)),
        "invalid Node heap provider identity"
    );
    let fields = data["fields"]
        .as_array()
        .filter(|f| (1..=128).contains(&f.len()))
        .context("missing V8 heap field inventory")?;
    let mut seen = BTreeSet::new();
    for description in fields {
        ensure!(
            seen.insert(field(&description["name"])?)
                && matches!(
                    description["unit"].as_str(),
                    Some("bytes" | "count" | "flag" | "native")
                )
                && matches!(
                    description["quantity"].as_str(),
                    Some("gauge" | "cumulative")
                ),
            "invalid or duplicate heap field definition"
        );
    }
    ensure!(
        data["selected"].as_array().is_some_and(|names| names
            .iter()
            .all(|n| n.as_str().is_some_and(|s| seen.contains(s)))),
        "selected V8 heap field unavailable"
    );
    ensure!(
        serde_json::to_vec(data)?.len() <= 64 * 1024,
        "oversized V8 heap inventory"
    );
    Ok(data.clone())
}
