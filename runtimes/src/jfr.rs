use crate::{
    Error, Extraction, Limits, Result, into_object, object, record, schema, text, unsigned,
};
use hunin_core::records::{Clock, FieldType, Record, RecordSchema, RecordTime};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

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
    let mut rows = doc.rows("samples")?;
    let header = std::mem::take(&mut doc.fields);
    if text(&header, "runtime", limits)? != "hotspot" {
        return Err(Error("expected HotSpot JFR extraction".into()));
    }
    text(&header, "version", limits)?;
    let mut result = Extraction::new(
        limits,
        json!({"format":"jfr.execution-samples","meaning":"sampled execution stacks, not invocation counts or per-call cpu duration"}),
    );
    result.schemas = schemas();
    doc.stream(&mut result)?;
    result.clocks = clocks();
    let mut mismatched = BTreeSet::new();
    let mut truncated = 0u64;
    for (index, sample) in rows.iter()?.enumerate() {
        let mut payload = into_object(sample?)?;
        if payload
            .get("truncated")
            .and_then(Value::as_bool)
            .ok_or_else(|| Error("missing JFR stack truncation outcome".into()))?
        {
            truncated = truncated
                .checked_add(1)
                .ok_or_else(|| Error("JFR truncated sample count overflow".into()))?;
        }
        let timestamp = payload
            .get("timestamp_ns")
            .and_then(Value::as_i64)
            .ok_or_else(|| Error("invalid JFR timestamp".into()))?;
        let frames = payload
            .remove("frames")
            .ok_or_else(|| Error("missing JFR stack".into()))?;
        let mut sample = record(
            format!("sample:{index}"),
            "jfr.sample",
            subject,
            Value::Object(payload),
        );
        sample.time = Some(RecordTime {
            clock: "jfr-instant".into(),
            start: timestamp,
            end: None,
            uncertainty: 0,
        });
        let Value::Array(frames) = frames else {
            return Err(Error("JFR frames must be an array".into()));
        };
        for (ordinal, frame) in frames.into_iter().enumerate() {
            let mut payload = into_object(frame)?;
            let class = text(&payload, "class", limits)?.to_string();
            let method = text(&payload, "method", limits)?.to_string();
            text(&payload, "descriptor", limits)?;
            let function = format!("{class}.{method}");
            if payload
                .get("expected_class_file_sha256")
                .is_some_and(Value::is_string)
                && payload
                    .get("class_file_sha256")
                    .is_some_and(Value::is_string)
                && payload["expected_class_file_sha256"] != payload["class_file_sha256"]
                && mismatched.len() < 32
                && mismatched.insert(class.clone())
            {
                result.warnings.push(format!(
                    "class-file build mismatch for {class}; source location left unresolved"
                ));
            }
            payload.insert("sample".into(), json!(index));
            payload.insert("ordinal".into(), json!(ordinal));
            let mut frame = record(
                format!("frame:{index}:{ordinal}"),
                "jfr.frame",
                subject,
                Value::Object(payload),
            );
            frame.function = Some(function.clone());
            frame.time = sample.time.clone();
            if let (Some(source), Some(line)) = (
                frame.payload["source"].as_str(),
                frame.payload["line"].as_i64(),
            ) && line > 0
            {
                frame.location = Some(format!("{source}:{line}"));
            }
            if ordinal == 0 {
                sample.function = Some(function);
                sample.location = frame.location.clone();
            }
            result.push(frame)?;
        }
        result.push(sample)?;
    }
    let lost = unsigned(&header, "lost_samples")?;
    if lost > 0 {
        result.capture_complete = false;
        result.warnings.push(format!(
            "JFR extraction dropped {lost} samples at its budget"
        ));
    }
    if truncated > 0 {
        result.capture_complete = false;
        result.warnings.push(format!(
            "JFR reported {truncated} truncated sample stacks; available frames remain retained"
        ));
    }
    if header
        .get("unsupported_event_types")
        .and_then(|types| types.get("jdk.DataLoss"))
        .and_then(Value::as_u64)
        .is_some_and(|count| count > 0)
    {
        result.capture_complete = false;
        result.warnings.push("JFR reported native data-loss events; their count is retained, lost-byte details are outside this selected event decoder".into());
    }
    result.push(record(
        "recording".into(),
        "jfr.recording",
        subject,
        Value::Object(header),
    ))?;
    Ok(result)
}

#[derive(Debug)]
pub struct MethodCost<'a> {
    pub function: &'a str,
    pub class_id: Option<u64>,
    pub descriptor: &'a str,
    pub self_samples: usize,
    pub inclusive_samples: usize,
}

#[derive(Debug)]
pub struct Costs<'a> {
    pub methods: Vec<MethodCost<'a>>,
    pub unresolved: usize,
}

/// aggregate a single retained recording. frame order in storage is immaterial.
pub fn costs(records: &[Record]) -> Result<Costs<'_>> {
    let mut methods = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut leaves = BTreeSet::new();
    let samples = records.iter().filter(|r| r.schema == "jfr.sample").count();
    if records
        .iter()
        .filter(|r| r.schema == "jfr.recording")
        .count()
        != 1
    {
        return Err(Error("expected one jfr recording".into()));
    }
    for frame in records.iter().filter(|r| r.schema == "jfr.frame") {
        let p = object(&frame.payload)?;
        let sample = unsigned(p, "sample")?;
        if sample >= samples as u64 {
            return Err(Error("missing jfr sample".into()));
        }
        let function = frame
            .function
            .as_deref()
            .ok_or_else(|| Error("missing jfr method".into()))?;
        let descriptor = p
            .get("descriptor")
            .and_then(Value::as_str)
            .ok_or_else(|| Error("missing jfr descriptor".into()))?;
        let class_id = p.get("class_id").and_then(Value::as_u64);
        let key = (function, descriptor, class_id);
        let cost = methods.entry(key).or_insert(MethodCost {
            function,
            descriptor,
            class_id,
            self_samples: 0,
            inclusive_samples: 0,
        });
        if unsigned(p, "ordinal")? == 0 {
            if !leaves.insert(sample) {
                return Err(Error("duplicate jfr leaf".into()));
            }
            cost.self_samples += 1;
        }
        if seen.insert((sample, key)) {
            cost.inclusive_samples += 1;
        }
    }
    Ok(Costs {
        methods: methods.into_values().collect(),
        unresolved: samples - leaves.len(),
    })
}

pub fn clocks() -> Vec<Clock> {
    vec![Clock{id:"jfr-instant".into(),ticks_per_second:1_000_000_000,
    description:"JDK RecordingFile decoded Instant; source resolution and helper clock alignment are not inferred".into()}]
}

pub fn schemas() -> Vec<RecordSchema> {
    vec![
        schema(
            "jfr.recording",
            "JFR settings, runtime and extraction coverage",
            &[
                ("runtime", FieldType::String, None, "JVM implementation"),
                (
                    "version",
                    FieldType::String,
                    None,
                    "actual JDK runtime version",
                ),
                (
                    "period_ns",
                    FieldType::Unsigned,
                    Some("nanoseconds"),
                    "requested execution-sampling period",
                ),
                (
                    "lost_samples",
                    FieldType::Unsigned,
                    Some("samples"),
                    "known extraction budget loss",
                ),
            ],
        ),
        schema(
            "jfr.sample",
            "one observed JFR execution sample",
            &[
                (
                    "timestamp_ns",
                    FieldType::Signed,
                    Some("nanoseconds"),
                    "JDK-decoded event timestamp",
                ),
                ("state", FieldType::String, None, "JFR sampled thread state"),
                (
                    "truncated",
                    FieldType::Boolean,
                    None,
                    "JFR reports stack truncation",
                ),
                (
                    "thread_java_id",
                    FieldType::Nullable(Box::new(FieldType::Signed)),
                    None,
                    "recorded Java thread id, null when absent",
                ),
                (
                    "thread_os_id",
                    FieldType::Nullable(Box::new(FieldType::Signed)),
                    None,
                    "recorded OS thread id, null when absent",
                ),
                (
                    "thread_name",
                    FieldType::Nullable(Box::new(FieldType::String)),
                    None,
                    "recorded Java thread name",
                ),
            ],
        ),
        schema(
            "jfr.frame",
            "one frame belonging to an execution sample",
            &[
                (
                    "sample",
                    FieldType::Unsigned,
                    None,
                    "source-local sample ordinal",
                ),
                (
                    "ordinal",
                    FieldType::Unsigned,
                    None,
                    "stack ordinal, leaf first",
                ),
                ("class", FieldType::String, None, "recorded declaring class"),
                (
                    "class_id",
                    FieldType::Unsigned,
                    None,
                    "recording-local class identity",
                ),
                (
                    "loader_id",
                    FieldType::Nullable(Box::new(FieldType::Unsigned)),
                    None,
                    "recording-local class-loader identity",
                ),
                ("method", FieldType::String, None, "recorded method name"),
                (
                    "descriptor",
                    FieldType::String,
                    None,
                    "JVM method descriptor",
                ),
                (
                    "line",
                    FieldType::Signed,
                    None,
                    "recorded line, negative means unavailable",
                ),
                (
                    "source",
                    FieldType::Nullable(Box::new(FieldType::String)),
                    None,
                    "matched prepared-class SourceFile or null",
                ),
                (
                    "class_file_sha256",
                    FieldType::Nullable(Box::new(FieldType::String)),
                    None,
                    "prepared class resource hash; does not prove loaded bytes after class redefinition",
                ),
                (
                    "expected_class_file_sha256",
                    FieldType::Nullable(Box::new(FieldType::String)),
                    None,
                    "prepared compiler manifest hash; mismatches prevent source binding",
                ),
            ],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recursive_samples_count_once_and_method_identities_stay_separate() {
        let frame = |class, descriptor| json!({"class_id":class,"class":"A","method":"read","descriptor":descriptor});
        let sample = |frames: Value| json!({"timestamp_ns":123,"truncated":false,"frames":frames});
        let f = frame(1, "()V");
        let raw = json!({"runtime":"hotspot","version":"25","lost_samples":0,"samples":[
            sample(json!([f,f,frame(1,"(I)V")])),sample(json!([frame(2,"()V"),f])),sample(json!([]))
        ]});
        let mut rows = extract(raw.to_string().as_bytes(), "test", Limits::default())
            .unwrap()
            .records;
        rows.reverse();
        let summary = costs(&rows).unwrap();
        assert_eq!(summary.unresolved, 1);
        assert_eq!(summary.methods.len(), 3);
        let m = summary
            .methods
            .iter()
            .find(|m| m.class_id == Some(1) && m.descriptor == "()V")
            .unwrap();
        assert_eq!((m.self_samples, m.inclusive_samples), (1, 2));
        let overload = summary
            .methods
            .iter()
            .find(|m| m.descriptor == "(I)V")
            .unwrap();
        assert_eq!((overload.self_samples, overload.inclusive_samples), (0, 1));
    }
}
