mod clock;
mod launch;
mod schema;

pub use clock::clocks;
pub use launch::prepare;
pub use schema::schemas;

use crate::{Error, Extraction, Limits, Result, array, input, object, record, text, unsigned};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub fn extract(bytes: &[u8], subject: &str, limits: Limits) -> Result<Extraction> {
    let document = input(bytes, limits)?;
    if text(&document, "format", limits)? != "hunin-eventpipe-v1"
        || text(&document, "traceevent", limits)? != "4.0.0"
        || text(&document, "runtime", limits)? != "10.0.15"
    {
        return Err(Error(
            "unsupported EventPipe extraction or runtime version".into(),
        ));
    }
    let clock = clock::Projection::read(&document)?;
    let mut extraction = Extraction::new(
        limits,
        json!({"format":"hunin-eventpipe-v1","meaning":"EventPipe sampled thread time and runtime events; not scheduler-confirmed process cpu ownership"}),
    );
    extraction.schemas = schemas();
    extraction.clocks = clocks();
    let frames = array(&document, "frames")?;
    let stacks = array(&document, "stacks")?;
    let events = array(&document, "events")?;
    let mut frame_map = BTreeMap::new();
    let mut stack_map = BTreeMap::new();
    for value in frames {
        let frame = object(value)?;
        let id = unsigned(frame, "id")?;
        if frame_map.insert(id, value).is_some() {
            return Err(Error("duplicate EventPipe code address identity".into()));
        }
        let mut observed = record(
            format!("frame:{id}"),
            "eventpipe.frame",
            subject,
            value.clone(),
        );
        observed.function = nullable_text(frame, "function", limits)?.map(str::to_owned);
        let file = nullable_text(frame, "source_file", limits)?;
        let line = nullable_unsigned(frame, "source_line")?;
        if file.is_some() != line.is_some() {
            return Err(Error(
                "EventPipe source file/line association is incomplete".into(),
            ));
        }
        if let (Some(file), Some(line)) = (file, line) {
            if line == 0 {
                return Err(Error("EventPipe source line is zero".into()));
            }
            observed.location = Some(format!("{file}:{line}"));
        }
        extraction.push(observed)?;
    }
    for value in stacks {
        let stack = object(value)?;
        let id = unsigned(stack, "id")?;
        let frame = unsigned(stack, "frame")?;
        let caller = nullable_unsigned(stack, "caller")?;
        if !frame_map.contains_key(&frame) || stack_map.insert(id, (frame, caller)).is_some() {
            return Err(Error("invalid EventPipe stack/frame identity".into()));
        }
        extraction.push(record(
            format!("stack:{id}"),
            "eventpipe.stack",
            subject,
            value.clone(),
        ))?;
    }
    for (_, caller) in stack_map.values() {
        if caller.is_some_and(|caller| !stack_map.contains_key(&caller)) {
            return Err(Error("unresolved EventPipe caller stack".into()));
        }
    }
    validate_depths(&stack_map)?;
    let mut identities = BTreeSet::new();
    for value in events {
        let event = object(value)?;
        let id = unsigned(event, "id")?;
        if !identities.insert(id) {
            return Err(Error("duplicate EventPipe event identity".into()));
        }
        let time = clock.time(event)?;
        let stack = nullable_unsigned(event, "stack")?;
        if stack.is_some_and(|stack| !stack_map.contains_key(&stack)) {
            return Err(Error("unresolved EventPipe event stack".into()));
        }
        let mut observed = record(
            format!("event:{id}"),
            "eventpipe.event",
            subject,
            value.clone(),
        );
        observed.time = Some(time);
        if let Some(stack) = stack {
            let frame = object(frame_map[&stack_map[&stack].0])?;
            observed.function = nullable_text(frame, "function", limits)?.map(str::to_owned);
            if let (Some(file), Some(line)) = (
                nullable_text(frame, "source_file", limits)?,
                nullable_unsigned(frame, "source_line")?,
            ) {
                observed.location = Some(format!("{file}:{line}"));
            }
        }
        extraction.push(observed)?;
    }
    let lost = unsigned(&document, "events_lost")?;
    if lost > 0 {
        extraction.capture_complete = false;
        extraction
            .warnings
            .push(format!("EventPipe reported {lost} lost events"));
    }
    for warning in array(&document, "warnings")? {
        let warning = warning
            .as_str()
            .filter(|warning| warning.len() <= limits.max_string_bytes)
            .ok_or_else(|| Error("invalid EventPipe warning".into()))?;
        extraction.warnings.push(warning.into());
    }
    let mut header = document;
    header.remove("frames");
    header.remove("stacks");
    header.remove("events");
    extraction.push(record(
        "profile".into(),
        "eventpipe.profile",
        subject,
        Value::Object(header),
    ))?;
    for observed in &extraction.records {
        let schema = extraction
            .schemas
            .iter()
            .find(|schema| schema.name == observed.schema)
            .expect("extractor schema");
        schema
            .validate_payload(&observed.payload)
            .map_err(|error| Error(error.to_string()))?;
    }
    Ok(extraction)
}

// a previously visited caller contributes its full depth. zero marks an
// unfinished path, so encountering it again means the stack contains a cycle.
fn validate_depths(stacks: &BTreeMap<u64, (u64, Option<u64>)>) -> Result<()> {
    const MAX_DEPTH: usize = 1024;
    let mut depths = BTreeMap::new();
    let mut pending = Vec::new();
    for &head in stacks.keys() {
        let mut next = Some(head);
        let mut depth = 0;
        while let Some(id) = next {
            if let Some(&known) = depths.get(&id) {
                if known == 0 {
                    return Err(Error("cyclic or excessive EventPipe stack depth".into()));
                }
                depth = known;
                break;
            }
            if pending.len() == MAX_DEPTH {
                return Err(Error("cyclic or excessive EventPipe stack depth".into()));
            }
            depths.insert(id, 0);
            pending.push(id);
            next = stacks[&id].1;
        }
        if depth + pending.len() > MAX_DEPTH {
            return Err(Error("cyclic or excessive EventPipe stack depth".into()));
        }
        while let Some(id) = pending.pop() {
            depth += 1;
            depths.insert(id, depth);
        }
    }
    Ok(())
}

fn nullable_text<'a>(
    object: &'a serde_json::Map<String, Value>,
    key: &str,
    limits: Limits,
) -> Result<Option<&'a str>> {
    match object.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.len() <= limits.max_string_bytes => Ok(Some(value)),
        _ => Err(Error(format!("invalid nullable EventPipe string {key}"))),
    }
}
fn nullable_unsigned(object: &serde_json::Map<String, Value>, key: &str) -> Result<Option<u64>> {
    match object.get(key) {
        Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| Error(format!("invalid EventPipe identity {key}"))),
        None => Err(Error(format!("missing EventPipe field {key}"))),
    }
}
