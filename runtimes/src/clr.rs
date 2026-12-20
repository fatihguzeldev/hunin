mod clock;
mod launch;
mod schema;

pub use clock::clocks;
pub use launch::prepare;
pub(crate) use launch::{OUTPUT, prepare_with_cache};
pub use schema::schemas;

use crate::profile::Index;
use crate::{Error, Extraction, Limits, Result, array, object, record, text, unsigned};
use serde_json::{Value, json};

pub fn extract(bytes: &[u8], subject: &str, limits: Limits) -> Result<Extraction> {
    extract_doc(
        crate::profile::Document::bytes(bytes, limits)?,
        subject,
        limits,
        None,
    )
}

pub(crate) fn extract_doc(
    mut doc: crate::profile::Document<'_>,
    subject: &str,
    limits: Limits,
    report: Option<&Value>,
) -> Result<Extraction> {
    let mut frames = doc.rows("frames")?;
    let mut stacks = doc.rows("stacks")?;
    let mut events = doc.rows("events")?;
    let document = std::mem::take(&mut doc.fields);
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
    let window = report.and_then(|report| clock.work_window(report));
    if window.is_none() && report.is_some_and(|r| r["outcome"] != "stopped_before_work") {
        extraction.capture_complete = false;
        extraction
            .warnings
            .push("eventpipe work window unavailable on the recorded clock".into());
    }
    doc.stream(&mut extraction)?;
    extraction.clocks = clocks();
    let frame_map = Index::new(doc.area)?;
    let stack_map = Index::new(doc.area)?;
    for value in frames.iter()? {
        let value = value?;
        let frame = object(&value)?;
        let id = unsigned(frame, "id")?;
        if frame_map.get(id)?.is_some() {
            return Err(Error("duplicate EventPipe code address identity".into()));
        }
        let function = nullable_text(frame, "function", limits)?.map(str::to_owned);
        let file = nullable_text(frame, "source_file", limits)?;
        let line = nullable_unsigned(frame, "source_line")?;
        let location = match (file, line) {
            (None, None) => None,
            (Some(_), Some(0)) => return Err(Error("EventPipe source line is zero".into())),
            (Some(file), Some(line)) => Some(format!("{file}:{line}")),
            _ => {
                return Err(Error(
                    "EventPipe source file/line association is incomplete".into(),
                ));
            }
        };
        let mut observed = record(format!("frame:{id}"), "eventpipe.frame", subject, value);
        observed.function = function;
        observed.location = location;
        frame_map.insert(id, (observed.function.clone(), observed.location.clone()))?;
        validated(&mut extraction, observed)?;
    }
    for value in stacks.iter()? {
        let value = value?;
        let stack = object(&value)?;
        let id = unsigned(stack, "id")?;
        let frame = unsigned(stack, "frame")?;
        let caller = nullable_unsigned(stack, "caller")?;
        if frame_map.get(frame)?.is_none() || !stack_map.insert(id, (frame, caller))? {
            return Err(Error("invalid EventPipe stack/frame identity".into()));
        }
        validated(
            &mut extraction,
            record(format!("stack:{id}"), "eventpipe.stack", subject, value),
        )?;
    }
    validate_depths(&stack_map, doc.area)?;
    let identities = Index::new(doc.area)?;
    for value in events.iter()? {
        let mut value = value?;
        let event = object(&value)?;
        let id = unsigned(event, "id")?;
        if !identities.insert(id, ())? {
            return Err(Error("duplicate EventPipe event identity".into()));
        }
        let (ticks, time) = clock.time(event)?;
        let stack = nullable_unsigned(event, "stack")?;
        value["during_work"] = json!(window.as_ref().map(|range| range.contains(&ticks)));
        let mut observed = record(format!("event:{id}"), "eventpipe.event", subject, value);
        observed.time = Some(time);
        if let Some(stack) = stack {
            let (frame_id, _) = stack_map
                .get(stack)?
                .ok_or_else(|| Error("unresolved EventPipe event stack".into()))?;
            (observed.function, observed.location) = frame_map
                .get(frame_id)?
                .ok_or_else(|| Error("unresolved EventPipe frame".into()))?;
        }
        validated(&mut extraction, observed)?;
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
    validated(
        &mut extraction,
        record(
            "profile".into(),
            "eventpipe.profile",
            subject,
            Value::Object(document),
        ),
    )?;
    Ok(extraction)
}

fn validated(out: &mut Extraction, row: hunin_core::records::Record) -> Result<()> {
    out.schemas
        .iter()
        .find(|schema| schema.name == row.schema)
        .expect("extractor schema")
        .validate_payload(&row.payload)
        .map_err(|e| Error(e.to_string()))?;
    out.push(row)
}

// a previously visited caller contributes its full depth. zero marks an
// unfinished path, so encountering it again means the stack contains a cycle.
fn validate_depths(
    stacks: &Index<(u64, Option<u64>)>,
    area: Option<&std::path::Path>,
) -> Result<()> {
    const MAX_DEPTH: usize = 1024;
    let depths = Index::<usize>::new(area)?;
    let mut pending = Vec::new();
    stacks.keys(|head| {
        let mut next = Some(head);
        let mut depth = 0;
        while let Some(id) = next {
            if let Some(known) = depths.get(id)? {
                if known == 0 {
                    return Err(Error("cyclic or excessive EventPipe stack depth".into()));
                }
                depth = known;
                break;
            }
            if pending.len() == MAX_DEPTH || pending.contains(&id) {
                return Err(Error("cyclic or excessive EventPipe stack depth".into()));
            }

            pending.push(id);
            next = stacks
                .get(id)?
                .ok_or_else(|| Error("unresolved EventPipe caller stack".into()))?
                .1;
        }
        if depth + pending.len() > MAX_DEPTH {
            return Err(Error("cyclic or excessive EventPipe stack depth".into()));
        }
        while let Some(id) = pending.pop() {
            depth += 1;
            depths.insert(id, depth)?;
        }
        Ok(())
    })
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
