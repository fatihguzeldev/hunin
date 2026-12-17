use crate::measurements::{condition_key, condition_value};
use hunin_core::{
    knowledge::retrieval::validate_selector,
    project::{Error, Result},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Identity of the attested components only. The producer owns the closure claim.
pub fn condition_identity(components: &BTreeMap<String, Value>) -> Result<Value> {
    if components.iter().any(|(name, v)| {
        name.trim().is_empty() || name.contains(char::is_control) || !condition_value(v)
    }) {
        return Err(Error::Invalid("condition components".into()));
    }
    let mut hash = Sha256::new();
    hash.update(b"hunin.conditions/1\0");
    hash.update(serde_json::to_vec(components)?);
    Ok(json!({"sha256":format!("{:x}",hash.finalize())}))
}

fn text(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && !s.contains(char::is_control) && s.len() <= 256)
}

fn exact(v: &Value, keys: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
}

/// Host methods are attestations by the embedding application. User contributions
/// may cite evidence, but cannot assert that a physical property was observed.
pub fn validate_snapshot(body: &Value, host: bool) -> Result<()> {
    let invalid = || Error::Invalid("invalid condition snapshot".into());
    validate_selector(&body["subject"])?;
    if body.as_object().ok_or_else(invalid)?.keys().any(|k| {
        !matches!(
            k.as_str(),
            "subject" | "point" | "run" | "definition" | "case" | "facts" | "missing"
        )
    }) || !matches!(
        body["point"].as_str(),
        Some("preparation" | "execution" | "target")
    ) || (body["point"] != "target" && body.get("run").is_none())
        || body.get("run").is_some_and(|r| {
            r["kind"] != "run" || r["id"].as_str().is_none() || !r["view"].is_u64()
        })
        || body.get("definition").is_some() != body.get("case").is_some()
        || body.get("definition").is_some_and(|r| {
            r["kind"] != "entry" || !text(&r["id"]) || !r["view"].is_u64() || !text(&body["case"])
        })
    {
        return Err(invalid());
    }
    let mut keys = BTreeSet::new();
    for list in ["facts", "missing"] {
        for item in body[list].as_array().ok_or_else(invalid)? {
            let key = item["key"].as_str().ok_or_else(invalid)?;
            if !condition_key(key) || !keys.insert(key) {
                return Err(invalid());
            }
            if list == "missing" {
                if !exact(item, &["key", "reason"])
                    || !matches!(
                        item["reason"].as_str(),
                        Some(
                            "absent"
                                | "unverified"
                                | "ambiguous"
                                | "incomplete"
                                | "unstable"
                                | "unsupported"
                        )
                    )
                {
                    return Err(invalid());
                }
                continue;
            }
            let source = &item["source"];
            let supported = if source == &json!({"declaration":true}) {
                matches!(item["basis"].as_str(), Some("declared" | "inferred"))
            } else if exact(source, &["method", "role"]) {
                host && text(&source["method"]) && text(&source["role"])
            } else {
                exact(source, &["ref", "field"])
                    && source["ref"].is_object()
                    && source["field"].as_array().is_some_and(|path| {
                        path.iter().all(|step| step.is_string() || step.is_u64())
                    })
                    && (host || item["basis"] != "observed")
            };
            if !exact(item, &["key", "value", "basis", "source"])
                || !condition_value(&item["value"])
                || !matches!(
                    item["basis"].as_str(),
                    Some("observed" | "declared" | "inferred")
                )
                || !supported
            {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

fn observed<'a>(snapshot: &'a Value, key: &str) -> std::result::Result<&'a Value, &'a str> {
    let fact = snapshot["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == key);
    let Some(fact) = fact else {
        let reason = snapshot["missing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"] == key)
            .and_then(|f| f["reason"].as_str())
            .unwrap_or("absent");
        return Err(reason);
    };
    if key == "consumer" && fact["basis"] == "declared" {
        return Ok(fact);
    }
    if fact["basis"] != "observed" || snapshot["point"] == "preparation" {
        return Err("unverified");
    }
    Ok(fact)
}

/// Compare two trusted, resolved snapshots. No process is started and the
/// result describes conditions only, independently of coverage or correctness.
pub fn assess(
    original: &Value,
    target: &Value,
    uses: &[&str],
    required: &[&str],
    view: u64,
) -> Result<Value> {
    let mut changed = Vec::new();
    let mut reasons = BTreeMap::new();
    let mut missing = BTreeSet::new();
    let mut details = BTreeMap::new();
    let mut requirements: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for key in required {
        if !condition_key(key) {
            return Err(Error::Invalid("unknown condition key".into()));
        }
        requirements.entry(key).or_default().insert("contract");
    }
    let mut absent = |key, reason| {
        missing.insert(key);
        reasons.insert(key, reason);
    };
    if uses.is_empty() {
        absent("use", "absent")
    }
    for &usage in uses {
        let mut add = |key| {
            requirements.entry(key).or_default().insert(usage);
        };
        if matches!(
            usage,
            "operation" | "frequency" | "order" | "cost" | "output"
        ) {
            for key in [
                "driver",
                "build",
                "dependencies",
                "input",
                "config",
                "runtime",
                "collector",
            ] {
                add(key)
            }
        }
        match usage {
            "operation" => {}
            "frequency" | "order" => add("caller"),
            "cost" => {
                add("host");
                add("warmup");
                add("clock");
            }
            "output" => add("oracle"),
            "location" => {
                add("build");
                add("mapping");
            }
            "constraint" => add("consumer"),
            _ => absent("use", "unsupported"),
        }
    }
    if target.is_null() {
        absent("target", "absent")
    } else {
        validate_snapshot(target, true)?
    }
    if original.is_null() {
        absent("original", "absent")
    } else {
        validate_snapshot(original, true)?
    }
    let definition = &original["definition"];
    let same_definition = !definition.is_null() && definition["id"] == target["definition"]["id"];
    if original["subject"] != target["subject"]
        || (!same_definition && (!definition.is_null() || !target["definition"].is_null()))
    {
        absent("subject", "unverified")
    } else if !target.is_null() && !original.is_null() {
        for (key, contracts) in requirements {
            let a = observed(original, key);
            let b = observed(target, key);
            details.insert(
                key,
                json!({"expected":a.ok(),"actual":b.ok(),"required_by":contracts}),
            );
            let reason = match (a, b) {
                _ if key.starts_with("project.") && !same_definition => "unverified",
                (Err(reason), _) | (_, Err(reason)) => reason,
                // A changed requirement invalidates the old premise. Equal
                // declarations alone cannot establish actual consumer identity.
                (Ok(a), Ok(b))
                    if key == "consumer"
                        && (a["basis"] == "declared" || b["basis"] == "declared") =>
                {
                    if a["value"] == b["value"] {
                        "unverified"
                    } else {
                        changed.push(key);
                        "different"
                    }
                }
                (Ok(a), Ok(b))
                    if a["source"]["method"] != b["source"]["method"]
                        || a["source"]["role"] != b["source"]["role"] =>
                {
                    "incomparable"
                }
                (Ok(a), Ok(b)) if a["value"] != b["value"] => {
                    changed.push(key);
                    "different"
                }
                _ => continue,
            };
            if reason != "different" {
                missing.insert(key);
            }
            reasons.insert(key, reason);
        }
    }
    let state = if !changed.is_empty() {
        "changed"
    } else if !missing.is_empty() {
        "unknown"
    } else {
        "matched"
    };
    Ok(
        json!({"state":state,"changed":changed,"missing":missing,"reasons":reasons,
        "details":details,"as_of":{"view":view,"target":target["point"]}}),
    )
}
