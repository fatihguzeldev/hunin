//! One bounded, end-of-work batch. Only explicit SDK launches interpret this format.
use crate::{Error, Extraction, Limits, Result, prepared::bounded_file, record, schema};
use hunin_core::{
    execution::PreparedLaunch,
    project::TargetRef,
    records::{FieldType, RecordSchema, SourceDefinition},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Node,
    Bun,
    Deno,
}

pub struct Probe {
    pub launch: PreparedLaunch,
    pub report: PathBuf,
    runtime: Runtime,
}

pub(crate) fn event_schema() -> RecordSchema {
    schema(
        "sdk.event",
        "project instrumentation, one invocation",
        &[
            (
                "name",
                FieldType::String,
                None,
                "project-defined measurement name",
            ),
            (
                "kind",
                FieldType::String,
                None,
                "measure, counter, mark or span",
            ),
            (
                "value",
                FieldType::Float,
                None,
                "reported number, aggregated count, offset or duration",
            ),
            (
                "unit",
                FieldType::String,
                None,
                "project unit, count, or ns relative to probe start",
            ),
        ],
    )
}

impl Probe {
    pub fn definition(&self, id: &str, target: &TargetRef) -> SourceDefinition {
        SourceDefinition {
            id: id.into(),
            target: Some(target.clone()),
            clocks: vec![],
            interpretation: "sdk-v1".into(),
            metadata: json!({"runtime":self.runtime,"origin":"project instrumentation","scope":"one probe, in-memory aggregation, no code profiler"}),
            schemas: vec![
                event_schema(),
                schema(
                    "prepared.report",
                    "probe output and export status",
                    &[
                        ("outcome", FieldType::String, None, "application status"),
                        (
                            "duration_ns",
                            FieldType::Unsigned,
                            Some("ns"),
                            "probe execution before batch export",
                        ),
                        (
                            "dropped",
                            FieldType::Unsigned,
                            None,
                            "events omitted by the SDK",
                        ),
                    ],
                ),
            ],
        }
    }
    pub fn extract(&self, subject: &str, limits: Limits) -> Result<Extraction> {
        let bytes = bounded_file(&self.report, limits.max_input_bytes.min(1024 * 1024))?;
        decode(&bytes, subject, limits)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    version: u32,
    duration_ns: u64,
    dropped: u64,
    events: Vec<(String, String, serde_json::Number, String)>,
    output: Value,
}

fn decode(bytes: &[u8], subject: &str, limits: Limits) -> Result<Extraction> {
    let batch: Batch =
        serde_json::from_slice(bytes).map_err(|e| Error(format!("invalid SDK batch: {e}")))?;
    let mut result = Extraction::new(
        limits,
        json!({"origin":"project instrumentation","version":1}),
    );
    let mut report = json!({"outcome":"completed"});
    project_batch(batch, subject, &mut report, &mut result)?;
    result.push(record(
        "prepared-report".into(),
        "prepared.report",
        subject,
        report,
    ))?;
    Ok(result)
}

fn project_batch(
    batch: Batch,
    subject: &str,
    report: &mut Value,
    result: &mut Extraction,
) -> Result<()> {
    if serde_json::to_vec(&batch.output)
        .map_err(|e| Error(e.to_string()))?
        .len()
        > 64 * 1024
    {
        return Err(Error(
            "SDK output exceeds 64 KiB, return a summary or digest".into(),
        ));
    }
    if batch.version != 1 || batch.events.len() > 1024 {
        return Err(Error("unsupported SDK version or event count".into()));
    }
    let count = batch.events.len();
    for (index, (kind, name, value, unit)) in batch.events.into_iter().enumerate() {
        let valid = match kind.as_str() {
            "mark" | "span" => {
                unit == "ns" && value.as_u64().is_some_and(|t| t <= batch.duration_ns)
            }
            "counter" => unit == "count" && value.as_i64().is_some(),
            "measure" => value.as_f64().is_some_and(f64::is_finite),
            _ => false,
        };
        if !valid
            || name.trim().is_empty()
            || name.chars().count() > 128
            || unit.trim().is_empty()
            || unit.chars().count() > 32
        {
            return Err(Error(format!("invalid SDK event {index}")));
        }
        result.push(record(
            format!("sdk-{index}"),
            "sdk.event",
            subject,
            json!({"kind":kind,"name":name,"value":value,"unit":unit}),
        ))?;
    }
    if batch.dropped > 0 {
        result.capture_complete = false;
        result
            .warnings
            .push(format!("SDK omitted {} events", batch.dropped));
    }
    report["duration_ns"] = json!(batch.duration_ns);
    report["events"] = json!(count);
    report["dropped"] = json!(batch.dropped);
    report["output"] = batch.output;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(events: Value) -> Value {
        json!({"version":1,"duration_ns":10,"events":events,"dropped":0,"output":{"count":2}})
    }

    #[test]
    fn validates_the_whole_batch_before_publication() {
        for row in [
            json!(["counter", "n", 0.5, "count"]),
            json!(["counter", "n", 1, "bytes"]),
            json!(["mark", "ready", 11, "ns"]),
            json!(["span", "operation", -1, "ns"]),
            json!(["measure", "", 0, "bytes"]),
            json!(["measure", "invalid", null, "bytes"]),
            json!(["measure", "name", 1, ""]),
            json!(["other", "n", 0, "ns"]),
        ] {
            let input = batch(json!([["measure", "ok", 0, "bytes"], row]));
            assert!(
                decode(
                    &serde_json::to_vec(&input).unwrap(),
                    "target",
                    Limits::default()
                )
                .is_err()
            );
        }
        let mut input = batch(json!([]));
        input["version"] = json!(2);
        assert!(
            decode(
                &serde_json::to_vec(&input).unwrap(),
                "target",
                Limits::default()
            )
            .is_err()
        );
        let too_many = batch(json!(vec![json!(["mark", "m", 1, "ns"]); 1025]));
        assert!(
            decode(
                &serde_json::to_vec(&too_many).unwrap(),
                "target",
                Limits::default()
            )
            .is_err()
        );
    }

    #[test]
    fn explicit_loss_is_not_measured_zero() {
        let mut input = batch(json!([["measure", "items", 0, "count"]]));
        input["dropped"] = json!(2);
        let bytes = serde_json::to_vec(&input).unwrap();
        let result = decode(&bytes, "target", Limits::default()).unwrap();
        assert!(!result.capture_complete);
        assert_eq!(result.records[0].payload["value"], 0);
        assert_eq!(result.records[1].payload["dropped"], 2);
        assert_eq!(result.records[1].payload["output"], json!({"count":2}));
        assert!(
            decode(
                &bytes,
                "target",
                Limits {
                    max_records: 1,
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
}
