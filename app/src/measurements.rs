//! Portable measurement definitions. Executable plans are separate host grants.
use crate::probe::Collector;
use hunin_core::project::{Error, Result};
use hunin_core::records::{CustomSchemas, FieldType};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

fn require(ok: bool, field: &str) -> Result<()> {
    if !ok {
        return Err(Error::Invalid(format!("measurement {field}")));
    }
    Ok(())
}

fn name(s: &str, limit: usize) -> bool {
    s.len() <= limit && !s.trim().is_empty() && !s.contains(char::is_control)
}

fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub fn condition_key(key: &str) -> bool {
    matches!(
        key,
        "build"
            | "mapping"
            | "driver"
            | "dependencies"
            | "input"
            | "config"
            | "runtime"
            | "collector"
            | "caller"
            | "clock"
            | "host"
            | "warmup"
            | "oracle"
            | "consumer"
    ) || key
        .strip_prefix("project.")
        .is_some_and(|s| name(s, 256 - 8))
}

pub fn condition_value(v: &Value) -> bool {
    v.is_boolean()
        || v.is_i64()
        || v.is_string()
        || (v.as_object().is_some_and(|obj| obj.len() == 1)
            && v["sha256"].as_str().is_some_and(digest))
}

fn text<'a>(value: &'a Value, field: &str, limit: usize) -> Result<&'a str> {
    value[field]
        .as_str()
        .filter(|s| name(s, limit))
        .ok_or_else(|| Error::Invalid(format!("measurement {field}")))
}

fn fields(value: &Value, required: &[&str], optional: &[&str]) -> Result<()> {
    require(value.is_object(), "object")?;
    for key in required {
        require(value.get(key).is_some(), key)?;
    }
    for key in value.as_object().unwrap().keys() {
        require(
            required.contains(&key.as_str()) || optional.contains(&key.as_str()),
            key,
        )?;
    }
    Ok(())
}

fn driver(d: &Value) -> Result<()> {
    let kind = text(d, "kind", 256)?;
    text(d, "name", 256)?;
    text(d, "version", 256)?;
    match kind {
        "probe" => {
            fields(d, &["kind", "name", "version", "collector"], &["function"])?;
            let collector: Collector = serde_json::from_value(d["collector"].clone())?;
            let function = d
                .get("function")
                .map(|_| text(d, "function", 256))
                .transpose()?;
            require(
                collector != Collector::Metrics || function.is_none(),
                "function requires profiling",
            )?;
            if collector == Collector::Monitor {
                require(
                    function.is_some_and(|f| hunin_runtimes::sdk::monitor::validate(f).is_ok()),
                    "monitor function",
                )?;
            }
            Ok(())
        }
        "native" | "capture" => fields(d, &["kind", "name", "version"], &[]),
        "import" => {
            fields(d, &["kind", "name", "version", "sha256"], &[])?;
            require(d["sha256"].as_str().is_some_and(digest), "parser sha256")
        }
        _ => Err(Error::Invalid("measurement driver kind".into())),
    }
}

fn array<'a>(v: &'a Value, field: &str) -> Result<&'a Vec<Value>> {
    v[field]
        .as_array()
        .ok_or_else(|| Error::Invalid(format!("measurement {field}")))
}

fn conditions(v: &Value) -> Result<()> {
    let mut controls = BTreeSet::new();
    let mut variables = BTreeSet::new();
    for item in array(v, "controls")? {
        let key = item.as_str().unwrap_or_default();
        require(condition_key(key) && controls.insert(key), "controls")?;
    }
    for item in array(v, "variables")? {
        let key = item.as_str().unwrap_or_default();
        require(
            condition_key(key)
                && !controls.contains(key)
                && variables.insert(key)
                && !matches!(key, "driver" | "collector" | "oracle" | "method"),
            "variables",
        )?;
    }
    let mut fixed = BTreeMap::new();
    for (key, case) in named_map(v, "cases")? {
        require(name(key, 256), "case name")?;
        fields(case, &["expected"], &[])?;
        let expected = case["expected"]
            .as_object()
            .ok_or_else(|| Error::Invalid("measurement expected conditions".into()))?;
        for (key, value) in expected {
            require(condition_value(value), "condition type")?;
            if controls.contains(key.as_str()) {
                require(
                    fixed.insert(key, value).is_none_or(|old| old == value),
                    "inconsistent control",
                )?;
            } else {
                require(variables.contains(key.as_str()), "undeclared condition")?;
            }
        }
    }
    Ok(())
}

fn named_map<'a>(v: &'a Value, field: &str) -> Result<&'a serde_json::Map<String, Value>> {
    v[field]
        .as_object()
        .filter(|m| (1..=64).contains(&m.len()))
        .ok_or_else(|| Error::Invalid(format!("measurement {field}")))
}

fn selection(q: &Value, count: bool, schemas: &CustomSchemas) -> Result<()> {
    text(q, "source", 256)?;
    let schema = text(q, "schema", 256)?;
    let custom = schemas.get(schema);
    require(
        if custom.is_some() {
            q.get("version").is_none()
        } else {
            q["version"]
                .as_u64()
                .is_some_and(|n| n > 0 && n <= u32::MAX as u64)
        },
        "schema version",
    )?;
    if !count {
        text(q, "field", 256)?;
    }
    require(
        q["where"].as_object().is_some_and(|m| {
            m.len() <= 16
                && m.iter()
                    .all(|(k, v)| name(k, 256) && !v.is_object() && !v.is_array())
        }),
        "where",
    )?;
    if let Some(contract) = custom {
        let projected = contract.projection(schema);
        for (field, value) in q["where"].as_object().unwrap() {
            require(
                projected
                    .fields
                    .get(field)
                    .is_some_and(|f| f.kind.supports_equality()),
                "scalar predicate",
            )?;
            contract.validate_field(field, value)?;
        }
        if let Some(field) = q["field"].as_str() {
            if let Some(expected) = q.get("expected") {
                contract.validate_field(field, expected)?;
            } else {
                let spec = projected
                    .fields
                    .get(field)
                    .ok_or_else(|| Error::Invalid(format!("unknown field {field}")))?;
                let kind = if let FieldType::Nullable(inner) = &spec.kind {
                    inner.as_ref()
                } else {
                    &spec.kind
                };
                require(
                    matches!(
                        kind,
                        FieldType::Signed | FieldType::Unsigned | FieldType::Float
                    ) && spec.unit.as_deref() == q["unit"].as_str(),
                    "numeric field with explicit unit",
                )?;
                if q.get("evidence").is_some() {
                    require(*kind != FieldType::Float, "integer total")?;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn custom_schemas(v: &Value) -> Result<CustomSchemas> {
    Ok(v.get("schemas")
        .map(CustomSchemas::parse)
        .transpose()?
        .unwrap_or_default())
}

/// Validate a portable definition before constructing a capability revision.
pub fn validate(v: &Value) -> Result<()> {
    require(
        serde_json::to_vec(v)?.len() <= 65536,
        "portable definition size",
    )?;
    fields(
        v,
        &[
            "format",
            "key",
            "operation",
            "driver",
            "cases",
            "controls",
            "variables",
            "quantities",
            "checks",
        ],
        &["selectors", "schemas"],
    )?;
    require(v["format"] == "measurement/1", "format")?;
    text(v, "key", 256)?;
    text(v, "operation", 512)?;
    if v.get("selectors").is_some() {
        let selectors = array(v, "selectors")?;
        require(selectors.len() <= 16, "selector limit")?;
        for (index, s) in selectors.iter().enumerate() {
            hunin_core::knowledge::retrieval::validate_selector(s)?;
            require(!selectors[..index].contains(s), "duplicate selector")?;
        }
    }
    driver(&v["driver"])?;
    conditions(v)?;
    validate_outputs(v, &custom_schemas(v)?)
}

pub fn validate_outputs(v: &Value, schemas: &CustomSchemas) -> Result<()> {
    let quantities = v["quantities"]
        .as_object()
        .filter(|m| m.len() <= 64 && (!m.is_empty() || !schemas.is_empty()))
        .ok_or_else(|| Error::Invalid("measurement quantities".into()))?;
    for (key, q) in quantities {
        validate_quantity_with_schemas(key, q, schemas)?;
    }
    validate_checks(v, schemas)
}

pub(crate) fn validate_checks(v: &Value, schemas: &CustomSchemas) -> Result<()> {
    let checks = array(v, "checks")?;
    require(checks.len() <= 64, "check limit")?;
    let mut scopes = BTreeSet::new();
    for check in checks {
        require(
            scopes.insert(text(check, "scope", 256)?),
            "duplicate check scope",
        )?;
        match text(check, "mode", 256)? {
            "output_equals" => fields(check, &["mode", "scope", "expected"], &[])?,
            "record_equals" => {
                fields(
                    check,
                    &[
                        "mode", "scope", "expected", "source", "schema", "where", "field",
                    ],
                    &["version"],
                )?;
                selection(check, false, schemas)?;
            }
            _ => return Err(Error::Invalid("measurement check mode".into())),
        }
    }
    Ok(())
}

pub fn validate_quantity(key: &str, q: &Value) -> Result<()> {
    validate_quantity_with_schemas(key, q, &CustomSchemas::default())
}
pub fn validate_quantity_with_schemas(key: &str, q: &Value, schemas: &CustomSchemas) -> Result<()> {
    require(name(key, 512), "metric name")?;
    fields(
        q,
        &[
            "population",
            "boundary",
            "source",
            "schema",
            "where",
            "unit",
            "derive",
        ],
        &["field", "version", "evidence"],
    )?;
    text(q, "population", 4096)?;
    text(q, "boundary", 4096)?;
    let unit = text(q, "unit", 256)?;
    let method = text(q, "derive", 256)?;
    require(
        matches!(method, "value" | "count" | "sum" | "mean" | "p95"),
        "derive",
    )?;
    let count = method == "count";
    require(
        !count || (unit == "count" && q.get("field").is_none()),
        "count",
    )?;
    selection(q, count, schemas)?;
    if let Some(e) = q.get("evidence") {
        fields(e, &["kind", "coverage", "scope", "zero"], &[])?;
        let scope = e["scope"].as_str().unwrap_or_default();
        require(
            !scope.trim().is_empty()
                && scope.len() <= 4096
                && unit == "count"
                && matches!(
                    e["coverage"].as_str(),
                    Some("exhaustive" | "partial" | "unknown")
                ),
            "occurrence coverage or scope",
        )?;
        let schema = q["schema"].as_str().unwrap();
        match e["kind"].as_str() {
            Some("occurrence_total") => {
                require(
                    method == "value" && e["zero"] == "explicit",
                    "explicit occurrence total",
                )?;
                if schema == "sdk.event" {
                    require(
                        q["where"]["kind"] == "counter"
                            && q["where"]["name"].as_str().is_some_and(|s| name(s, 256)),
                        "exact SDK counter",
                    )?;
                }
            }
            Some("one_per_occurrence") => {
                require(
                    count
                        && e["zero"] == "empty_stream"
                        && schemas.get(schema).is_none_or(|c| c.many())
                        && !matches!(
                            schema,
                            "v8.sample"
                                | "jfr.sample"
                                | "native.sample"
                                | "native.aggregate"
                                | "pprof.sample"
                                | "wall.stack"
                                | "python.cprofile"
                                | "python.cprofile-function"
                                | "python.cprofile-edge"
                                | "php.monitor"
                        )
                        && (schema != "sdk.event"
                            || matches!(
                                q["where"]["kind"].as_str(),
                                Some("measure" | "span" | "mark")
                            )),
                    "individual occurrence stream",
                )?;
            }
            _ => return Err(Error::Invalid("occurrence evidence kind".into())),
        }
    }
    if !count && q["schema"] == "sdk.event" {
        require(
            q["where"]["unit"] == unit && q["field"] == "value",
            "SDK unit or field",
        )?;
    }
    Ok(())
}

mod register;
pub use register::{FromRun, Origin};

use hunin_core::{knowledge::Store, project::ProjectBinding};

/// The host holds the policy grant for the entire call, including publication.
/// Registration cannot install an executable or authorize a launch.
pub struct Registry<'a> {
    pub store: &'a Store,
    pub project: &'a ProjectBinding,
    pub register: bool,
    pub artifacts: bool,
}

mod host;
pub use host::{Binding, Decoder, Grant, Host, Invocation, Plan, validate_probe_outputs};

mod owner;
pub(crate) use owner::finish_launch;
pub use owner::{Cancellation, Worker};
