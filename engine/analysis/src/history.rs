use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Compare only the dependencies supplied for the proposed use. Absence of
/// visible counterevidence cannot stand in for authority over the whole scope.
pub fn relevance(previous: &Value, current: &Value, scope_complete: bool) -> Result<Value> {
    if !scope_complete {
        return Ok(json!({"assessment":"inconclusive","reason":"full evidence scope unavailable"}));
    }
    let before = previous
        .as_object()
        .context("expected prior dependency map")?;
    let after = current
        .as_object()
        .context("expected current dependency map")?;
    let keys = before.keys().chain(after.keys()).collect::<BTreeSet<_>>();
    let mut matched = vec![];
    let mut missing = vec![];
    let mut changed = vec![];
    let mut blocked = vec![];
    for key in keys {
        let old = &previous[key];
        let new = &current[key];
        if unknown(old) || unknown(new) {
            missing.push(key);
        } else if old == new {
            matched.push(key);
        } else {
            changed.push(json!({"key":key,"before":old,"after":new}));
        }
        if invalid(key, new) {
            blocked.push(key)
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
        json!({"assessment":assessment,"matched":matched,"missing":missing,"changed":changed,"blocked":blocked}),
    )
}

fn unknown(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => matches!(
            s.as_str(),
            "" | "unknown" | "unavailable" | "pending" | "missing"
        ),
        Value::Object(o) => o.is_empty() || o.values().any(unknown),
        Value::Array(a) => a.iter().any(unknown),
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
