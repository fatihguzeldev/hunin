//! source-specific runtime observation and extraction.

mod artifact;
pub use artifact::{Export, open_regular};
pub mod browser;
pub mod clr;
pub mod context;
pub mod jfr;
pub mod php;
pub mod pprof;
pub mod prepared;
mod profile;
pub mod python;
pub mod ruby;
pub mod sdk;
pub mod source_maps;
pub mod v8;

pub use prepared::{PreparedRuntime, RuntimeKind, prepare};

pub mod helpers {
    pub const INSPECTOR: &str = include_str!("../helpers/node/inspector.cjs");
    pub const PYTHON: &str = include_str!("../helpers/python.py");
    pub const RUBY: &str = include_str!("../helpers/ruby.rb");
    pub const JFR: &str = include_str!("../helpers/HuninJfr.java");
    pub const GO: &str = include_str!("../helpers/go.go");
    pub const PHP: &str = include_str!("../helpers/php.php");
}

use hunin_core::records::{Clock, FieldSchema, FieldType, Record, RecordSchema};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_input_bytes: usize,
    pub max_records: usize,
    pub max_output_bytes: usize,
    pub max_string_bytes: usize,
}

impl Limits {
    /// cumulative limits for owned, disk-backed decoders only.
    pub fn profile() -> Self {
        Self {
            max_input_bytes: usize::MAX,
            max_records: usize::MAX,
            max_output_bytes: usize::MAX,
            ..Self::default()
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_input_bytes: 16 * 1024 * 1024,
            max_records: 100_000,
            max_output_bytes: 64 * 1024 * 1024,
            max_string_bytes: 64 * 1024,
        }
    }
}

#[derive(Debug)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

/// keep raw diagnostics queryable without counting them as workload observations.
pub fn in_work_profile(row: &Record) -> bool {
    match row.schema.as_str() {
        "xdebug.cost" => row.payload["during_work"] == true,
        "eventpipe.event" => {
            row.payload["during_work"] == true
                && row.payload["provider"] == "Microsoft-DotNETCore-SampleProfiler"
                && row.payload["stack"].is_u64()
        }
        _ => true,
    }
}

#[derive(Debug)]
pub struct Extraction {
    /// producer export completeness within its declared scope; resolution diagnostics are separate.
    pub capture_complete: bool,
    pub schemas: Vec<RecordSchema>,
    pub clocks: Vec<Clock>,
    /// ordered prefix staged on disk, followed by the in-memory tail.
    pub spill: Option<hunin_core::records::Spool>,
    pub records: Vec<Record>,
    tail_bytes: usize,
    pub metadata: Value,
    pub custom: Option<Result<sdk::Delivery>>,
    pub warnings: Vec<String>,
    output_bytes: usize,
    limits: Limits,
}

impl Extraction {
    fn new(limits: Limits, metadata: Value) -> Self {
        Self {
            capture_complete: true,
            schemas: vec![],
            clocks: vec![],
            spill: None,
            tail_bytes: 0,
            records: vec![],
            metadata,
            custom: None,
            warnings: vec![],
            output_bytes: 0,
            limits,
        }
    }

    pub fn enable_spill(&mut self, area: &std::path::Path) -> Result<()> {
        if self.spill.is_none() {
            self.spill = Some(
                hunin_core::records::Spool::checked(area, hunin_platforms::capacity::check_space)
                    .map_err(|e| Error(e.to_string()))?,
            );
        }
        Ok(())
    }
    pub fn record_count(&self) -> usize {
        self.spill.as_ref().map_or(0, |s| s.len()) + self.records.len()
    }
    pub fn flush_spill(&mut self) -> Result<()> {
        if let Some(file) = self.spill.as_mut() {
            for row in self.records.drain(..) {
                file.push(&row).map_err(|e| Error(e.to_string()))?;
            }
            self.tail_bytes = 0;
        }
        Ok(())
    }
    fn push(&mut self, record: Record) -> Result<()> {
        if self.record_count() >= self.limits.max_records {
            return Err(Error("extracted record budget exceeded".into()));
        }
        let mut pending = vec![&record.payload];
        while let Some(value) = pending.pop() {
            match value {
                Value::String(text) if text.len() > self.limits.max_string_bytes => {
                    return Err(Error("source string budget exceeded".into()));
                }
                Value::Object(fields) => {
                    if fields
                        .keys()
                        .any(|key| key.len() > self.limits.max_string_bytes)
                    {
                        return Err(Error("source key budget exceeded".into()));
                    }
                    pending.extend(fields.values());
                }
                Value::Array(values) => pending.extend(values),
                _ => {}
            }
        }
        let bytes = record.encoded_len().map_err(|error| match error {
            hunin_core::project::Error::Limit(_) => {
                Error("extracted record exceeds core's 1 MiB or nesting limit".into())
            }
            other => Error(other.to_string()),
        })?;
        self.output_bytes = self
            .output_bytes
            .checked_add(bytes)
            .ok_or_else(|| Error("output byte count overflow".into()))?;
        if self.output_bytes > self.limits.max_output_bytes {
            return Err(Error("extracted byte budget exceeded".into()));
        }
        if self.spill.is_some() {
            if self.records.len() >= hunin_core::records::MAX_BATCH_RECORDS
                || self.tail_bytes + bytes > hunin_core::records::MAX_BATCH_BYTES
            {
                self.flush_spill()?;
            }
            self.tail_bytes += bytes;
        }
        self.records.push(record);
        Ok(())
    }
}

fn input(bytes: &[u8], limits: Limits) -> Result<Map<String, Value>> {
    if bytes.len() > limits.max_input_bytes {
        return Err(Error("source input byte budget exceeded".into()));
    }
    match serde_json::from_slice(bytes).map_err(|e| Error(e.to_string()))? {
        Value::Object(document) => Ok(document),
        _ => Err(Error("source document must be an object".into())),
    }
}

fn take_array(object: &mut Map<String, Value>, key: &str) -> Result<Vec<Value>> {
    match object.remove(key) {
        Some(Value::Array(values)) => Ok(values),
        _ => Err(Error(format!("{key} must be an array"))),
    }
}

fn into_object(value: Value) -> Result<Map<String, Value>> {
    match value {
        Value::Object(fields) => Ok(fields),
        _ => Err(Error("expected an object record".into())),
    }
}

fn array<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a Vec<Value>> {
    object
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| Error(format!("{key} must be an array")))
}
fn unsigned(object: &Map<String, Value>, key: &str) -> Result<u64> {
    object
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| Error(format!("{key} must be an unsigned integer")))
}
fn text<'a>(object: &'a Map<String, Value>, key: &str, limits: Limits) -> Result<&'a str> {
    let text = object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| Error(format!("{key} must be a string")))?;
    if text.len() > limits.max_string_bytes {
        return Err(Error(format!("{key} exceeds string budget")));
    }
    Ok(text)
}
fn object(value: &Value) -> Result<&Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| Error("expected an object record".into()))
}
fn schema(
    name: &str,
    description: &str,
    fields: &[(&str, FieldType, Option<&str>, &str)],
) -> RecordSchema {
    RecordSchema {
        name: name.into(),
        version: 1,
        description: description.into(),
        fields: fields
            .iter()
            .map(|(name, kind, unit, meaning)| {
                (
                    (*name).into(),
                    FieldSchema {
                        kind: kind.clone(),
                        required: true,
                        unit: unit.map(str::to_string),
                        meaning: (*meaning).into(),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>(),
    }
}
fn record(id: String, schema: &str, subject: &str, payload: Value) -> Record {
    Record {
        id,
        schema: schema.into(),
        schema_version: 1,
        subject: subject.into(),
        time: None,
        function: None,
        location: None,
        operation: None,
        payload,
    }
}
