// Validate application contributions independently. In particular a malformed
// link must not make navigation fail for the rest of the recording.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

fn identifier(value: &Value) -> bool {
    value.is_u64()
        || value
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 4096)
}

pub(crate) fn validate(row: &mut Value) -> Result<()> {
    ensure!(
        !row.as_object()
            .unwrap()
            .keys()
            .any(|key| key.starts_with('_')),
        "reserved observation metadata"
    );
    for name in ["worker", "producer", "context", "task", "event_id"] {
        if let Some(value) = row.get(name) {
            ensure!(identifier(value), "invalid {name}");
        }
    }
    if row["kind"] == "check" {
        ensure!(row.get("value").is_some(), "missing check value");
    }
    if let Some(fields) = row.get("fields") {
        for (path, description) in fields.as_object().context("expected field declarations")? {
            ensure!(
                path.starts_with("value.")
                    && path.len() < 4096
                    && path.split('.').all(|s| !s.is_empty())
                    && description.is_object(),
                "expected value member declaration"
            );
            for key in ["unit", "meaning"] {
                if let Some(value) = description.get(key) {
                    ensure!(
                        value.as_str().is_some_and(|s| !s.is_empty()),
                        "invalid field {key}"
                    );
                }
            }
            ensure!(
                description.get("unit").is_some() || description.get("meaning").is_some(),
                "field declaration needs unit or meaning"
            );
        }
    }
    if let Some(links) = row.get_mut("links") {
        for link in links.as_array_mut().context("expected links array")? {
            ensure!(
                link["type"].as_str().is_some_and(|s| !s.is_empty())
                    && ["from", "to"].iter().all(|key| {
                        identifier(&link[*key])
                            || link[*key].as_object().is_some_and(|m| !m.is_empty())
                    }),
                "invalid link"
            );
            if let Some(claim) = link.get("authority")
                && claim != "application"
            {
                link["reported_authority"] = claim.clone();
            }
            link["authority"] = json!("application");
        }
    }
    Ok(())
}
