use crate::{Error, Extraction, Result, into_object, object, record, text, unsigned};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn extract(
    nodes: Vec<Value>,
    subject: &str,
    extracted: &mut Extraction,
) -> Result<BTreeMap<u64, usize>> {
    let mut frames = BTreeMap::new();
    let mut children_by_parent = BTreeMap::new();
    let mut has_parent = BTreeSet::new();
    for node in nodes {
        let mut payload = into_object(node)?;
        let id = unsigned(&payload, "id")?;
        let children = payload.remove("children");
        let ticks = payload.remove("positionTicks");
        if frames.insert(id, extracted.records.len()).is_some() {
            return Err(Error("duplicate profile node identity".into()));
        }
        push_frame(id, payload, subject, extracted)?;
        let mut child_ids = Vec::new();
        if let Some(children) = children {
            let Value::Array(children) = children else {
                return Err(Error("children must be an array".into()));
            };
            for (ordinal, child) in children.into_iter().enumerate() {
                let child = child
                    .as_u64()
                    .ok_or_else(|| Error("invalid child identity".into()))?;
                if !has_parent.insert(child) {
                    return Err(Error("profile node has multiple parents".into()));
                }
                child_ids.push(child);
                extracted.push(record(
                    format!("edge:{id}:{child}"),
                    "v8.edge",
                    subject,
                    json!({"parent":id,"child":child,"ordinal":ordinal}),
                ))?;
            }
        }
        children_by_parent.insert(id, child_ids);
        if let Some(ticks) = ticks {
            let Value::Array(ticks) = ticks else {
                return Err(Error("positionTicks must be an array".into()));
            };
            for (ordinal, tick) in ticks.into_iter().enumerate() {
                let mut tick = into_object(tick)?;
                unsigned(&tick, "line")?;
                unsigned(&tick, "ticks")?;
                tick.insert("node".into(), json!(id));
                extracted.push(record(
                    format!("tick:{id}:{ordinal}"),
                    "v8.position-tick",
                    subject,
                    Value::Object(tick),
                ))?;
            }
        }
    }
    validate_tree(children_by_parent, has_parent)?;
    Ok(frames)
}

fn validate_tree(mut children: BTreeMap<u64, Vec<u64>>, has_parent: BTreeSet<u64>) -> Result<()> {
    if has_parent.iter().any(|id| !children.contains_key(id)) {
        return Err(Error("unresolved profile child".into()));
    }
    let mut pending: Vec<_> = children
        .keys()
        .filter(|id| !has_parent.contains(id))
        .copied()
        .collect();
    if pending.len() != 1 {
        return Err(Error("profile must have one root".into()));
    }
    while let Some(id) = pending.pop() {
        let next = children
            .remove(&id)
            .ok_or_else(|| Error("cyclic profile ancestry".into()))?;
        pending.extend(next);
    }
    if !children.is_empty() {
        return Err(Error("disconnected or cyclic profile ancestry".into()));
    }
    Ok(())
}

fn push_frame(
    id: u64,
    payload: serde_json::Map<String, Value>,
    subject: &str,
    extracted: &mut Extraction,
) -> Result<()> {
    let unknown: Vec<_> = payload
        .keys()
        .filter(|k| !["id", "callFrame", "hitCount", "deoptReason"].contains(&k.as_str()))
        .collect();
    if !unknown.is_empty() {
        extracted.warnings.push(format!(
            "node {id}: retained uninterpreted fields {unknown:?}"
        ));
    }
    let frame = object(
        payload
            .get("callFrame")
            .ok_or_else(|| Error("missing callFrame".into()))?,
    )?;
    let function = text(frame, "functionName", extracted.limits)?;
    text(frame, "scriptId", extracted.limits)?;
    text(frame, "url", extracted.limits)?;
    for field in ["lineNumber", "columnNumber"] {
        if frame.get(field).and_then(Value::as_i64).is_none() {
            return Err(Error(format!("invalid {field}")));
        }
    }
    let function = (!function.is_empty()).then(|| function.to_owned());
    let location = location(frame);
    let mut result = record(
        format!("node:{id}"),
        "v8.node",
        subject,
        Value::Object(payload),
    );
    result.function = function;
    result.location = location;
    extracted.push(result)
}

fn location(frame: &serde_json::Map<String, Value>) -> Option<String> {
    let url = frame.get("url")?.as_str()?;
    let line = frame.get("lineNumber")?.as_u64()?;
    let column = frame.get("columnNumber")?.as_u64()?;
    if url.is_empty() {
        None
    } else {
        Some(format!("{url}:{}:{}", line + 1, column + 1))
    }
}
