use crate::profile::Index;
use crate::{
    Error, Extraction, Limits, Result, into_object, object, record, schema, text, unsigned,
};
use hunin_core::records::{FieldType, Record};
use serde_json::{Value, json};
use std::borrow::Cow;

const SCHEMA_VERSION: u32 = 2;
pub(crate) const THREAD_SCOPE: &str =
    "cProfile function and caller/callee aggregates do not identify their contributing threads";

/// interprets a retained cProfile header, including profiles from the v1
/// recorder which labeled all entries as bootstrap-thread observations.
/// the original producer metadata remains available in `header.payload`.
pub fn profile_metadata(header: &Record) -> Result<Cow<'_, Value>> {
    if header.schema != "python.cprofile" || !header.payload.is_object() {
        return Err(Error("expected a python.cprofile header".into()));
    }
    match header.schema_version {
        1 => {
            let mut metadata = header.payload.clone();
            metadata["thread_coverage"] = json!("unknown");
            Ok(Cow::Owned(metadata))
        }
        SCHEMA_VERSION if header.payload["thread_coverage"] == "unknown" => {
            Ok(Cow::Borrowed(&header.payload))
        }
        _ => Err(Error("unsupported cProfile header interpretation".into())),
    }
}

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
    let mut rows = doc.rows("functions")?;
    let mut root = std::mem::take(&mut doc.fields);
    let runtime = text(&root, "runtime", limits)?;
    if !["cpython", "pypy"].contains(&runtime) {
        return Err(Error("unsupported python profiler runtime".into()));
    }
    text(&root, "version", limits)?;
    let identities = Index::new(doc.area)?;
    for function in rows.iter()? {
        let row = function?;
        let function = object(&row)?;
        if !identities.insert(unsigned(function, "id")?, ())? {
            return Err(Error("duplicate python function identity".into()));
        }
    }
    let mut extracted = Extraction::new(
        limits,
        json!({"format":"python.cprofile","time_meaning":"profiler elapsed seconds; aggregate, not process cpu or per-invocation timestamps"}),
    );
    extracted.schemas = schemas();
    doc.stream(&mut extracted)?;
    let mut unresolved_edges = 0u64;
    let mut unresolved_calls = 0u64;
    let mut invalid_times = 0usize;
    for function in rows.iter()? {
        let mut payload = into_object(function?)?;
        let id = unsigned(&payload, "id")?;
        let name = text(&payload, "name", limits)?.to_string();
        invalid_times += normalize_costs(&mut payload)?;
        let callees = payload
            .remove("callees")
            .ok_or_else(|| Error("missing caller/callee coverage".into()))?;
        let mut function = profile_record(
            format!("function:{id}"),
            "python.cprofile-function",
            subject,
            Value::Object(payload),
        );
        function.function = Some(name);
        if let (Some(file), Some(line)) = (
            function.payload["file"].as_str(),
            function.payload["line"].as_u64(),
        ) {
            if file.len() > limits.max_string_bytes {
                return Err(Error("python filename exceeds budget".into()));
            }
            function.location = Some(format!("{file}:{line}"));
        }
        extracted.push(function)?;
        let Value::Array(callees) = callees else {
            return Err(Error("callees must be an array".into()));
        };
        for (ordinal, callee) in callees.into_iter().enumerate() {
            let mut callee = into_object(callee)?;
            invalid_times += normalize_costs(&mut callee)?;
            if let Some(target) = callee.get("callee").and_then(Value::as_u64) {
                if identities.get(target)?.is_none() {
                    return Err(Error("unresolved python callee identity".into()));
                }
            } else {
                unresolved_edges += 1;
                unresolved_calls = unresolved_calls
                    .checked_add(unsigned(&callee, "calls")?)
                    .ok_or_else(|| crate::Error("unresolved callee call count overflow".into()))?;
            }
            callee.insert("caller".into(), json!(id));
            extracted.push(profile_record(
                format!("edge:{id}:{ordinal}"),
                "python.cprofile-edge",
                subject,
                Value::Object(callee),
            ))?;
        }
    }
    extracted.metadata["callee_resolution"] = json!({"unresolved_edges":unresolved_edges,"reported_calls_on_unresolved_edges":unresolved_calls,"meaning":"callee_code and per-edge statistics retained; missing aggregate identity does not imply dropped records"});
    if unresolved_edges > 0 {
        extracted.warnings.push(format!("{unresolved_edges} callee aggregate identities unavailable ({unresolved_calls} reported calls); code and edge statistics retained"));
    }
    if invalid_times > 0 {
        extracted.capture_complete = false;
        extracted.warnings.push(format!(
            "{invalid_times} negative cProfile elapsed values retained as reported values; those timing components are unavailable"
        ));
    }
    // getstats() has no thread identities. older helpers inferred the population
    // from the thread which enabled the profiler.
    root.insert("thread_coverage".into(), json!("unknown"));
    extracted.push(profile_record(
        "profile".into(),
        "python.cprofile",
        subject,
        Value::Object(root),
    ))?;
    Ok(extracted)
}

fn profile_record(id: String, name: &str, subject: &str, payload: Value) -> Record {
    let mut result = record(id, name, subject, payload);
    result.schema_version = SCHEMA_VERSION;
    result
}

fn normalize_costs(value: &mut serde_json::Map<String, Value>) -> Result<usize> {
    let mut invalid = 0;
    unsigned(value, "calls")?;
    unsigned(value, "recursive_calls")?;
    for name in ["total_seconds", "self_seconds"] {
        let number = value
            .get(name)
            .and_then(Value::as_f64)
            .ok_or_else(|| Error(format!("invalid {name}")))?;
        if !number.is_finite() {
            return Err(Error(format!("invalid {name}")));
        }
        if number < 0.0 {
            let raw = value
                .insert(name.into(), Value::Null)
                .expect("validated field");
            value.insert(format!("reported_{name}"), raw);
            invalid += 1;
        }
    }
    Ok(invalid)
}

pub fn schemas() -> Vec<hunin_core::records::RecordSchema> {
    let mut schemas = vec![
        schema(
            "python.cprofile",
            "profiler runtime and coverage metadata",
            &[
                ("runtime", FieldType::String, None, "python implementation"),
                (
                    "version",
                    FieldType::String,
                    None,
                    "actual interpreter version",
                ),
                ("thread_coverage", FieldType::String, None, THREAD_SCOPE),
            ],
        ),
        schema(
            "python.cprofile-function",
            "deterministic function aggregates",
            &[
                (
                    "id",
                    FieldType::Unsigned,
                    None,
                    "source-local function identity",
                ),
                (
                    "name",
                    FieldType::String,
                    None,
                    "code-object or builtin name",
                ),
                (
                    "file",
                    FieldType::Nullable(Box::new(FieldType::String)),
                    None,
                    "python source path; null for builtin entries",
                ),
                (
                    "line",
                    FieldType::Nullable(Box::new(FieldType::Unsigned)),
                    None,
                    "code declaration line; null when unavailable",
                ),
                (
                    "calls",
                    FieldType::Unsigned,
                    Some("calls"),
                    "total call count",
                ),
                (
                    "recursive_calls",
                    FieldType::Unsigned,
                    Some("calls"),
                    "recursive calls",
                ),
                (
                    "total_seconds",
                    FieldType::Nullable(Box::new(FieldType::Float)),
                    Some("seconds"),
                    "inclusive profiler elapsed time; null when the producer value is negative",
                ),
                (
                    "self_seconds",
                    FieldType::Nullable(Box::new(FieldType::Float)),
                    Some("seconds"),
                    "exclusive profiler elapsed time; null when the producer value is negative",
                ),
            ],
        ),
        schema(
            "python.cprofile-edge",
            "observed caller/callee aggregates",
            &[
                ("caller", FieldType::Unsigned, None, "caller function id"),
                (
                    "callee",
                    FieldType::Nullable(Box::new(FieldType::Unsigned)),
                    None,
                    "callee function id, null for unresolved or ambiguous source identities",
                ),
                (
                    "calls",
                    FieldType::Unsigned,
                    Some("calls"),
                    "observed edge call count",
                ),
                (
                    "recursive_calls",
                    FieldType::Unsigned,
                    Some("calls"),
                    "recursive edge calls",
                ),
                (
                    "total_seconds",
                    FieldType::Nullable(Box::new(FieldType::Float)),
                    Some("seconds"),
                    "inclusive elapsed on this edge; null when the producer value is negative",
                ),
                (
                    "self_seconds",
                    FieldType::Nullable(Box::new(FieldType::Float)),
                    Some("seconds"),
                    "exclusive elapsed on this edge; null when the producer value is negative",
                ),
            ],
        ),
    ];
    for schema in &mut schemas {
        schema.version = SCHEMA_VERSION;
    }
    schemas
}
