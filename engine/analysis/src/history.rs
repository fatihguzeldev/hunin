use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Compare only the dependencies supplied for the proposed use. Absence of
/// visible counterevidence cannot stand in for authority over the whole scope.
pub fn relevance(previous: &Value, current: &Value, scope_complete: bool) -> Result<Value> {
    applicability(previous, current, scope_complete, "", &[])
}

/// Each named use has different minimum evidence. Custom purposes keep
/// the original all-facts comparison unless a narrower rule is supplied.
pub fn applicability(
    previous: &Value,
    current: &Value,
    scope_complete: bool,
    purpose: &str,
    additional: &[Value],
) -> Result<Value> {
    if !scope_complete {
        return Ok(json!({"assessment":"inconclusive","reason":"full evidence scope unavailable"}));
    }
    let before = previous
        .as_object()
        .context("expected prior dependency map")?;
    let after = current
        .as_object()
        .context("expected current dependency map")?;
    let base: &[&str] = match purpose {
        "locate_code" => &["module", "image_sha256", "generation", "mapping"],
        "occurrence" => &["operation", "caller", "input", "links", "population"],
        "order" => &[
            "operation",
            "caller",
            "input",
            "links",
            "population",
            "clock",
        ],
        "transfer_cost" => &[
            "work",
            "implementation",
            "dependencies",
            "input",
            "environment",
            "device",
            "preparation",
            "clock",
            "mode",
        ],
        "reuse_decision" => &["constraint", "consumer", "output"],
        _ => &[],
    };
    let mut required: BTreeSet<_> = base.iter().copied().collect();
    ensure!(additional.len() <= 128, "too many additional requirements");
    for name in additional {
        let key = name
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .context("required facts must be named")?;
        required.insert(key);
    }
    let supplied = before
        .keys()
        .chain(after.keys())
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    if required.is_empty() || purpose == "reuse_decision" {
        required.extend(&supplied);
    }
    let mut outside = vec![];
    let keys = supplied.union(&required);
    let mut matched = vec![];
    let mut missing = vec![];
    let mut changed = vec![];
    let mut blocked = vec![];
    let digest_missing = |v: &Value| {
        v.as_str()
            .is_none_or(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    for &key in keys {
        let old = &previous[key];
        let new = &current[key];
        // Failed validity conditions cannot be hidden by omitting their
        // names from a narrower rule.
        if invalid(key, new) || invalid(key, old) {
            blocked.push(key)
        }
        if !required.contains(key) {
            outside.push(json!({"key":key,"before":old,"after":new}));
            continue;
        }
        if unknown(old)
            || unknown(new)
            || (key == "image_sha256" && (digest_missing(old) || digest_missing(new)))
        {
            missing.push(key);
        } else if old == new {
            matched.push(key);
        } else {
            changed.push(json!({"key":key,"before":old,"after":new}));
        }
    }
    let assessment = if !changed.is_empty() {
        "changed"
    } else if matched.is_empty() || !blocked.is_empty() || !missing.is_empty() {
        "inconclusive"
    } else {
        "supported"
    };
    Ok(
        json!({"assessment":assessment,"required":required,"outside_rule":outside,"matched":matched,"missing":missing,"changed":changed,"blocked":blocked}),
    )
}

fn unknown(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => matches!(
            s.trim(),
            "" | "unknown" | "unavailable" | "pending" | "missing"
        ),
        Value::Object(o) => o.is_empty() || o.values().any(unknown),
        Value::Array(a) => a.is_empty() || a.iter().any(unknown),
        _ => false,
    }
}

fn invalid(key: &str, v: &Value) -> bool {
    match v {
        Value::String(s) => matches!(
            s.as_str(),
            "failed" | "conflicting" | "withdrawn" | "retracted" | "skipped" | "invalidated"
        ),
        Value::Bool(x) => match key {
            "passed" | "valid" | "check" | "complete" => !*x,
            "withdrawn" | "retracted" | "conflicting" => *x,
            _ => false,
        },
        Value::Object(o) => o.iter().any(|(key, v)| invalid(key, v)),
        Value::Array(a) => a.iter().any(|v| invalid(key, v)),
        _ => false,
    }
}
