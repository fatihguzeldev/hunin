//! Bound and validate the same batch in standalone reports and profiled output.
use super::Delivery;
use crate::{Error, Extraction, Limits, Result, artifact::bounded_file, record};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

const MAX_BATCH_BYTES: usize = 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;

pub(super) fn read(path: &Path, subject: &str, limits: Limits) -> Result<Extraction> {
    let bytes = bounded_file(path, limits.max_input_bytes.min(MAX_BATCH_BYTES))?;
    decode(&bytes, subject, limits)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch<'a> {
    version: u32,
    duration_ns: u64,
    dropped: u64,
    #[serde(borrow)]
    events: &'a serde_json::value::RawValue,
    #[serde(borrow)]
    output: &'a serde_json::value::RawValue,
    #[serde(default, borrow, deserialize_with = "present")]
    custom: Option<&'a serde_json::value::RawValue>,
}

fn present<'a, D: serde::Deserializer<'a>>(
    d: D,
) -> std::result::Result<Option<&'a serde_json::value::RawValue>, D::Error> {
    Deserialize::deserialize(d).map(Some)
}

fn parse_batch(bytes: &[u8]) -> Result<Batch<'_>> {
    if bytes.len() > MAX_BATCH_BYTES {
        return Err(Error("SDK report exceeds 1 MiB".into()));
    }
    serde_json::from_slice(bytes).map_err(|_| Error("invalid SDK batch".into()))
}

fn decode(bytes: &[u8], subject: &str, limits: Limits) -> Result<Extraction> {
    let batch = parse_batch(bytes)?;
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

pub(crate) fn project_output(
    bytes: &[u8],
    subject: &str,
    report: &mut Value,
    result: &mut Extraction,
) -> Result<()> {
    if report["outcome"] != "completed" {
        result.capture_complete = false;
        result
            .warnings
            .push("probe failed before returning its SDK batch".into());
        return Ok(());
    }
    #[derive(Deserialize)]
    struct Envelope<'a> {
        #[serde(borrow)]
        output: &'a serde_json::value::RawValue,
    }
    let envelope: Envelope =
        serde_json::from_slice(bytes).map_err(|_| Error("invalid SDK envelope".into()))?;
    let batch = parse_batch(envelope.output.get().as_bytes())?;
    project_batch(batch, subject, report, result)
}

fn project_batch(
    batch: Batch,
    subject: &str,
    report: &mut Value,
    result: &mut Extraction,
) -> Result<()> {
    let strict = |raw: &serde_json::value::RawValue| {
        hunin_core::knowledge::parse(raw.get().as_bytes())
            .map_err(|_| Error("invalid SDK data, duplicate key or out-of-range number".into()))
    };
    let oversized = || Error("SDK output exceeds 64 KiB, return a summary or digest".into());
    if batch.output.get().len() > MAX_OUTPUT_BYTES {
        return Err(oversized());
    }
    let output = strict(batch.output)?;
    if serde_json::to_vec(&output)
        .map_err(|e| Error(e.to_string()))?
        .len()
        > MAX_OUTPUT_BYTES
    {
        return Err(oversized());
    }
    let events: Vec<(String, String, serde_json::Number, String)> =
        serde_json::from_value(strict(batch.events)?)
            .map_err(|_| Error("invalid SDK events".into()))?;
    if batch.version != 1 || events.len() > 1024 {
        return Err(Error("unsupported SDK version or event count".into()));
    }
    let count = events.len();
    for (index, (kind, name, value, unit)) in events.into_iter().enumerate() {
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
    result.custom = batch
        .custom
        .map(|raw| Delivery::decode(raw.get().as_bytes(), subject));
    report["duration_ns"] = json!(batch.duration_ns);
    report["events"] = json!(count);
    report["dropped"] = json!(batch.dropped);
    report["output"] = output;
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
    }

    #[test]
    fn profiled_reports_keep_the_same_limits_and_number_checks() {
        let check = |body: &str, valid: bool| {
            assert_eq!(
                decode(body.as_bytes(), "target", Limits::default()).is_ok(),
                valid,
                "standalone batch of {} bytes",
                body.len()
            );
            let data = format!(r#"{{"outcome":"completed","output":{body}}}"#);
            let mut report = serde_json::from_str(&data).unwrap();
            let mut result = Extraction::new(Limits::default(), json!({}));
            assert_eq!(
                project_output(data.as_bytes(), "target", &mut report, &mut result).is_ok(),
                valid,
                "embedded batch of {} bytes",
                body.len()
            );
        };
        let mut value = batch(json!([]));
        value["custom"] =
            json!({"rows":[],"status":{"empty":{"retained":0,"dropped":0,"complete":true}}});
        let body = value.to_string();
        let with_output =
            |output: &str, valid| check(&body.replace(r#"{"count":2}"#, output), valid);
        for invalid in [r#"{"key":1,"key":2}"#, "18446744073709551616"] {
            with_output(invalid, false);
        }
        for extra in 0..=2 {
            let valid = extra < 2;
            let events = batch(json!(vec![json!(["mark", "m", 1, "ns"]); 1023 + extra]));
            check(&events.to_string(), valid);
            let padding = " ".repeat(MAX_BATCH_BYTES - 1 + extra - body.len());
            check(&format!("{{{padding}{}", &body[1..]), valid);
            // Both strings occupy 65,535–65,537 bytes on the wire, including quotes.
            let tail = "x".repeat(1 + extra);
            for prefix in ["é".repeat(32766), r"\u0061".repeat(10922)] {
                with_output(&format!(r#""{prefix}{tail}""#), valid);
            }
        }
    }

    #[test]
    fn failed_probe_output_cannot_be_mistaken_for_a_completed_batch() {
        let mut report = json!({"outcome":"failed"});
        let mut extraction = Extraction::new(Limits::default(), json!({}));
        let envelope = json!({"output": batch(json!([["counter", "n", 2, "count"]]))});
        project_output(
            &serde_json::to_vec(&envelope).unwrap(),
            "target",
            &mut report,
            &mut extraction,
        )
        .unwrap();
        assert!(!extraction.capture_complete);
        assert!(extraction.records.is_empty());
        assert_eq!(report, json!({"outcome":"failed"}));
        assert!(extraction.custom.is_none());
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
    #[test]
    fn custom_parse_errors_preserve_the_application_result() {
        for payload in [r#"{"a":1,"a":2}"#, r#"{"a":18446744073709551616}"#] {
            let input=r#"{"version":1,"duration_ns":0,"dropped":0,"events":[],"output":true,"custom":{"rows":[["one",PAYLOAD]],"status":{"one":{"retained":1,"dropped":0,"complete":true}}}}"#.replace("PAYLOAD",payload);
            let extraction = decode(input.as_bytes(), "subject", Default::default()).unwrap();
            assert!(extraction.custom.unwrap().is_err());
            assert_eq!(extraction.records[0].payload["output"], true);
        }
    }
}
