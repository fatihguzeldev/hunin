mod nodes;
mod schema;

pub use schema::{clocks, schemas};

use crate::{Error, Extraction, Limits, Result, record};
use hunin_core::records::RecordTime;
use serde_json::{Value, json};

pub fn extract(bytes: &[u8], subject: &str, limits: Limits) -> Result<Extraction> {
    extract_doc(
        crate::profile::Document::bytes(bytes, limits)?,
        subject,
        limits,
    )
}

pub(crate) fn extract_doc(
    mut doc: crate::profile::Document<'_>,
    subject: &str,
    limits: Limits,
) -> Result<Extraction> {
    let mut nodes = doc.rows("nodes")?;
    let mut samples = doc
        .has("samples")
        .then(|| doc.rows("samples"))
        .transpose()?;
    let mut deltas = doc
        .has("timeDeltas")
        .then(|| doc.rows("timeDeltas"))
        .transpose()?;
    let root = std::mem::take(&mut doc.fields);
    if nodes.len() == 0 || nodes.len() > limits.max_records {
        return Err(Error("invalid profile node count".into()));
    }
    let start = root
        .get("startTime")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(|| Error("invalid startTime".into()))?;
    let end = root
        .get("endTime")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(|| Error("invalid endTime".into()))?;
    if start < 0.0 || end < start {
        return Err(Error("invalid profile clock interval".into()));
    }
    if samples.as_ref().map(|r| r.len()) != deltas.as_ref().map(|r| r.len()) {
        return Err(Error("sample and time-delta cardinalities differ".into()));
    }
    let mut extracted = Extraction::new(
        limits,
        json!({"format":"v8.cpu-profile","interpretation":"v8-profile-v1","samples_are_calls":false}),
    );
    extracted.clocks = clocks();
    extracted.schemas = schemas();
    doc.stream(&mut extracted)?;
    if samples.is_none() {
        extracted.capture_complete = false;
        extracted
            .warnings
            .push("profile supplied no sample/time-delta stream".into());
    }
    let frames = nodes::extract(&mut nodes, subject, &mut extracted, doc.area)?;
    let mut timestamp = root["startTime"]
        .as_i64()
        .or_else(|| (start < i64::MAX as f64).then_some(start.floor() as i64));
    let uncertainty = u64::from(root["startTime"].as_i64().is_none());
    if let (Some(samples), Some(deltas)) = (&mut samples, &mut deltas) {
        let mut mapped_clock = true;
        let mut last = None;
        for (ordinal, (node, delta)) in samples.iter()?.zip(deltas.iter()?).enumerate() {
            let node = node?
                .as_u64()
                .ok_or_else(|| Error("invalid sample node".into()))?;
            if last.as_ref().map(|(id, _)| *id) != Some(node) {
                last = Some((
                    node,
                    frames
                        .get(node)?
                        .ok_or_else(|| Error("unresolved sample node".into()))?,
                ));
            }
            let (_, (function, location)) = last.as_ref().expect("frame resolved above");
            let delta = delta?
                .as_i64()
                .ok_or_else(|| Error("invalid sample delta".into()))?;
            timestamp = timestamp.and_then(|value| value.checked_add(delta));
            if delta < 0 || timestamp.is_none() || timestamp.is_some_and(|value| value as f64 > end)
            {
                mapped_clock = false;
            }
            let mut sample = record(
                format!("sample:{ordinal}"),
                "v8.sample",
                subject,
                json!({"node":node,"delta_us":delta}),
            );
            if mapped_clock {
                sample.time = Some(RecordTime {
                    clock: "v8-profile".into(),
                    start: timestamp.unwrap(),
                    end: None,
                    uncertainty,
                });
            }
            sample.function.clone_from(function);
            sample.location.clone_from(location);
            extracted.push(sample)?;
        }
        if !mapped_clock {
            extracted
                .warnings
                .push("invalid source deltas: subsequent timestamps remain unprojected".into());
        }
    }

    extracted.push(record(
        "profile".into(),
        "v8.profile",
        subject,
        Value::Object(root),
    ))?;
    Ok(extracted)
}
