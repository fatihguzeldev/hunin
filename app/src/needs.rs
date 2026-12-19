//! a declaration describes what a successful observation could establish.
//! availability, permission, and the outcome of a real run are separate.
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub const NEEDS: [&str; 8] = [
    "value",
    "exact_count",
    "snapshot",
    "delta",
    "elapsed",
    "profile",
    "events",
    "intervals",
];
const ITEM: [&str; 5] = ["quantity", "population", "boundary", "need", "requirements"];
const DETAILS: [&str; 11] = [
    "collector",
    "function",
    "producer",
    "input",
    "build",
    "checks",
    "variable",
    "schemas",
    "quantities",
    "limits",
    "lifetime",
];

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Invalid {
    pub field: Vec<Value>,
    pub message: String,
}
type Result<T> = std::result::Result<T, Invalid>;

fn error(path: &[Value], key: &str, message: impl Into<String>) -> Invalid {
    let mut field = path.to_vec();
    field.push(json!(key));
    Invalid {
        field,
        message: message.into(),
    }
}

fn merge(dst: &mut Value, src: &Value, path: &[Value]) -> Result<()> {
    for (key, value) in src.as_object().unwrap() {
        if let Some(old) = dst.get_mut(key) {
            if value.is_object() && old.is_object() {
                let mut nested = path.to_vec();
                nested.push(json!(key));
                merge(old, value, &nested)?;
            } else if old != value {
                return Err(error(path, key, "conflicts with the proposal"));
            }
        } else {
            dst[key] = value.clone();
        }
    }
    Ok(())
}

/// merge only inert, explicitly supplied fields. a proposal never retains
/// project authority, a transport id, or permission to inspect the host.
pub fn proposal(args: &Value) -> Result<Value> {
    let mut p = args.get("proposal").cloned().unwrap_or_else(|| json!({}));
    if !p.is_object() {
        return Err(error(&[], "proposal", "expected object"));
    }
    let mut additions = args.clone();
    let obj = additions
        .as_object_mut()
        .ok_or_else(|| error(&[], "proposal", "expected object"))?;
    for k in ["project", "proposal", "verify_inputs", "numbers"] {
        obj.remove(k);
    }
    merge(&mut p, &additions, &[])?;
    for k in p.as_object().unwrap().keys() {
        if !ITEM.contains(&k.as_str())
            && !matches!(
                k.as_str(),
                "observations"
                    | "target"
                    | "runtime"
                    | "details"
                    | "method"
                    | "case"
                    | "from_run"
                    | "key"
                    | "trials"
            )
        {
            return Err(error(&[], k, "unknown planning field"));
        }
    }
    if p.get("target").is_some_and(|t| !t.is_object()) {
        return Err(error(&[], "target", "expected object"));
    }
    if let Some(t) = p.get("target") {
        if let Some(mode) = t.get("mode") {
            choice(
                mode,
                &[json!("target")],
                "mode",
                &["attach", "observe", "import", "launch"],
            )?;
        }
        if t.get("pid").is_some()
            && t.get("mode")
                .is_some_and(|m| m != "attach" && m != "observe")
        {
            return Err(error(
                &[json!("target")],
                "mode",
                "conflicting process identity",
            ));
        }
    }
    if let Some(from) = p.get("from_run") {
        for k in from
            .as_object()
            .ok_or_else(|| error(&[], "from_run", "expected derivation object"))?
            .keys()
        {
            if !matches!(
                k.as_str(),
                "run" | "request" | "records" | "sources" | "additions"
            ) {
                return Err(error(&[json!("from_run")], k, "unknown derivation field"));
            }
        }
    } else if p.get("key").is_some() {
        return Err(error(&[], "key", "destination key requires from_run"));
    }
    if let Some(d) = p.get("details") {
        let path = [json!("details")];
        if let Some(c) = d.get("collector") {
            serde_json::from_value::<crate::probe::Collector>(c.clone())
                .map_err(|e| error(&path, "collector", e.to_string()))?;
        }
        if let Some(f) = d.get("function") {
            identifier(f, &path, "function", 256)?;
            if d["collector"] == "metrics" {
                return Err(error(
                    &path,
                    "function",
                    "function requires a code collector",
                ));
            }
        }
        for k in d
            .as_object()
            .ok_or_else(|| error(&[], "details", "expected object"))?
            .keys()
        {
            if !DETAILS.contains(&k.as_str()) {
                return Err(error(
                    &[json!("details")],
                    k,
                    format!("expected one of {}", DETAILS.join(", ")),
                ));
            }
        }
    }
    if args.get("verify_inputs").is_some_and(|v| !v.is_boolean()) {
        return Err(error(&[], "verify_inputs", "expected boolean"));
    }
    for key in ["case", "runtime"] {
        if let Some(v) = p.get(key) {
            identifier(v, &[], key, 256)?;
        }
    }
    if p.get("case").is_some() && p.get("method").is_none() {
        return Err(error(&[], "case", "case requires method"));
    }
    if p.get("method").is_some()
        && [
            "quantities",
            "schemas",
            "checks",
            "input",
            "collector",
            "function",
        ]
        .iter()
        .any(|k| p["details"].get(k).is_some())
    {
        return Err(error(&[], "details", "cannot override a selected method"));
    }
    items(&p)?;
    Ok(p)
}

fn identifier<'a>(v: &'a Value, path: &[Value], key: &str, max: usize) -> Result<&'a str> {
    v.as_str().filter(|s|!s.trim().is_empty() && s.len()<=max && !s.contains(char::is_control)).ok_or_else(||error(path,key,format!("expected nonblank identifier up to {max} UTF-8 bytes without control characters")))
}

fn choice(value: &Value, path: &[Value], key: &str, choices: &[&str]) -> Result<()> {
    if !value.as_str().is_some_and(|s| choices.contains(&s)) {
        return Err(error(
            path,
            key,
            format!("expected one of {}", choices.join(", ")),
        ));
    }
    Ok(())
}

fn validate(o: &Value, path: &[Value]) -> Result<()> {
    if let Some(q) = o.get("quantity") {
        identifier(q, path, "quantity", 512)?;
    }
    for key in ["population", "boundary"] {
        if o.get(key).is_some_and(|v| {
            v.as_str()
                .is_none_or(|s| s.trim().is_empty() || s.len() > 4096)
        }) {
            return Err(error(
                path,
                key,
                "expected nonblank description up to 4096 UTF-8 bytes",
            ));
        }
    }
    if let Some(n) = o.get("need") {
        choice(n, path, "need", &NEEDS)?;
    }
    let Some(r) = o.get("requirements") else {
        return Ok(());
    };
    let Some(n) = o["need"].as_str() else {
        return Err(error(
            path,
            "need",
            format!("requirements need one of {}", NEEDS.join(", ")),
        ));
    };
    let allowed: &[&str] = match n {
        "delta" => &["unit", "kind"],
        "profile" => &["unit", "basis", "group_by"],
        "events" | "intervals" => &["fields", "order", "coverage"],
        _ => &["unit"],
    };
    let mut req = path.to_vec();
    req.push(json!("requirements"));
    for (key, v) in r
        .as_object()
        .ok_or_else(|| error(path, "requirements", "expected object"))?
    {
        if !allowed.contains(&key.as_str()) {
            return Err(error(
                &req,
                key,
                format!("expected one of {}", allowed.join(", ")),
            ));
        }
        match key.as_str() {
            "unit" if n == "exact_count" => choice(v, &req, key, &["count"])?,
            "unit" => {
                identifier(v, &req, key, 256)?;
            }
            "kind" => choice(v, &req, key, &["gauge", "counter"])?,
            "basis" => choice(
                v,
                &req,
                key,
                &[
                    "cpu_samples",
                    "wall_samples",
                    "thread_samples",
                    "elapsed",
                    "allocations",
                    "calls",
                ],
            )?,
            "group_by" => choice(
                v,
                &req,
                key,
                &["function", "stack", "location", "thread", "process"],
            )?,
            "order" => choice(v, &req, key, &["none", "source", "time"])?,
            "coverage" => choice(v, &req, key, &["observed", "exhaustive"])?,
            "fields" => {
                let fields = v
                    .as_array()
                    .filter(|a| (1..=64).contains(&a.len()))
                    .ok_or_else(|| error(&req, key, "expected 1–64 distinct field names"))?;
                let mut seen = BTreeSet::new();
                for f in fields {
                    if !seen.insert(identifier(f, &req, key, 256)?) {
                        return Err(error(&req, key, "duplicate field"));
                    }
                }
            }
            _ => unreachable!(),
        }
    }
    Ok(())
}

fn items(p: &Value) -> Result<Vec<(&str, &Value)>> {
    let Some(a) = p.get("observations") else {
        validate(p, &[])?;
        return Ok(vec![("result", p)]);
    };
    if let Some(k) = ITEM.iter().find(|k| p.get(**k).is_some()) {
        return Err(error(&[], k, "cannot mix single and multiple observations"));
    }
    let mut seen = BTreeSet::new();
    let mut result = vec![];
    for (i, o) in a
        .as_array()
        .filter(|a| (1..=64).contains(&a.len()))
        .ok_or_else(|| error(&[], "observations", "expected 1–64 observations"))?
        .iter()
        .enumerate()
    {
        let path = [json!("observations"), json!(i)];
        let key = identifier(&o["key"], &path, "key", 128)?;
        if !seen.insert(key) {
            return Err(error(&path, "key", "duplicate observation key"));
        }
        for field in o.as_object().unwrap().keys() {
            if field != "key" && !ITEM.contains(&field.as_str()) {
                return Err(error(&path, field, "unknown observation field"));
            }
        }
        if o.get("quantity").is_none() && o.get("need").is_none() {
            return Err(error(&path, "need", "expected quantity or need"));
        }
        validate(o, &path)?;
        result.push((key, o));
    }
    Ok(result)
}

mod matching;
pub(crate) use matching::selector;
pub use matching::{check, plan};
