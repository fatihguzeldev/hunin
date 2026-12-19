use crate::profile::{Index, Rows};
use crate::{Error, Extraction, Result, into_object, object, record, text, unsigned};
use serde_json::{Value, json};
type Projection = (Option<String>, Option<String>);

pub(super) fn extract(
    nodes: &mut Rows,
    subject: &str,
    extracted: &mut Extraction,
    area: Option<&std::path::Path>,
) -> Result<Index<Projection>> {
    let frames = Index::new(area)?;
    let parents = Index::new(area)?;
    for node in nodes.iter()? {
        let mut payload = into_object(node?)?;
        let id = unsigned(&payload, "id")?;
        let children = payload.remove("children");
        let ticks = payload.remove("positionTicks");
        if !frames.insert(id, push_frame(id, payload, subject, extracted)?)? {
            return Err(Error("duplicate profile node identity".into()));
        }

        if let Some(children) = children {
            let Value::Array(children) = children else {
                return Err(Error("children must be an array".into()));
            };
            for (ordinal, child) in children.into_iter().enumerate() {
                let child = child
                    .as_u64()
                    .ok_or_else(|| Error("invalid child identity".into()))?;
                if !parents.insert(child, id)? {
                    return Err(Error("profile node has multiple parents".into()));
                }

                extracted.push(record(
                    format!("edge:{id}:{child}"),
                    "v8.edge",
                    subject,
                    json!({"parent":id,"child":child,"ordinal":ordinal}),
                ))?;
            }
        }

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
    // each node has at most one parent. mark each upward walk by its
    // starting node so even a deep cycle requires no in-memory dfs stack.
    let visited = Index::new(area)?;
    let mut roots = 0;
    parents.keys(|child| {
        if frames.get(child)?.is_none() {
            return Err(Error("unresolved profile child".into()));
        }
        Ok(())
    })?;
    frames.keys(|head| {
        let mut id = head;
        loop {
            if let Some(owner) = visited.get(id)? {
                if owner == head {
                    return Err(Error("cyclic profile ancestry".into()));
                }
                break;
            }
            visited.insert(id, head)?;
            let Some(parent) = parents.get(id)? else {
                roots += 1;
                break;
            };
            id = parent;
        }
        Ok(())
    })?;
    if roots != 1 {
        return Err(Error("profile must have one root".into()));
    }
    Ok(frames)
}

fn push_frame(
    id: u64,
    payload: serde_json::Map<String, Value>,
    subject: &str,
    extracted: &mut Extraction,
) -> Result<Projection> {
    let unknown: Vec<_> = payload
        .keys()
        .filter(|k| !["id", "callFrame", "hitCount", "deoptReason"].contains(&k.as_str()))
        .collect();
    if !unknown.is_empty() && extracted.warnings.len() < 32 {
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
    result.function = function.clone();
    result.location = location.clone();
    extracted.push(result)?;
    Ok((function, location))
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
