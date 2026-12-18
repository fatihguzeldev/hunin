use super::{CoverageSnapshot, Language};
use crate::process::{Error, ErrorKind, Result};
use hunin_core::records::Record;
use serde_json::{Value, json};

fn object(value: &Value) -> Result<&serde_json::Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| Error::invalid("coverage object expected"))
}

fn array<'a>(value: &'a Value, key: &str) -> Result<&'a [Value]> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| {
            Error::new(
                ErrorKind::UnsupportedFormat,
                format!("coverage missing array:{key}"),
            )
        })
}

fn uint(value: &Value, key: &str) -> Result<u64> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::invalid(format!("coverage invalid unsigned field:{key}")))
}

fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| Error::invalid(format!("coverage missing string:{key}")))
}

fn fields_without(value: &Value, excluded: &[&str]) -> Result<Value> {
    Ok(Value::Object(
        object(value)?
            .iter()
            .filter(|(key, _)| !excluded.contains(&key.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    ))
}

fn source_position(row: &[Value], file: &str) -> Result<Option<String>> {
    let line = row
        .first()
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::invalid("coverage line must be unsigned"))?;
    if line == 0 {
        Ok(None)
    } else {
        Ok(Some(format!("{file}:{line}")))
    }
}

fn numeric_row(value: &Value, length: usize) -> Result<&[Value]> {
    let row = value
        .as_array()
        .ok_or_else(|| Error::invalid("coverage tuple expected"))?;
    if row.len() != length || row.iter().any(|v| v.as_u64().is_none()) {
        return Err(Error::new(
            ErrorKind::UnsupportedFormat,
            "unsupported coverage tuple layout",
        ));
    }
    Ok(row)
}

fn detail_value(kind: &str, value: &Value) -> Result<Value> {
    match kind {
        "branches" => {
            numeric_row(value, 9)?;
        }
        "expansions" => {
            object(value)?;
        }
        "mcdc_records" => return Ok(json!({"source_value": value})),
        _ => {}
    }
    Ok(value.clone())
}

pub fn parse_export(
    text: &str,
    binary_sha256: &str,
    language: Language,
    phase: &str,
    producer: Value,
) -> Result<CoverageSnapshot> {
    if text.len() > 64 * 1024 * 1024
        || phase.is_empty()
        || phase.len() > 64
        || !phase
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "invalid coverage phase or input budget",
        ));
    }
    if binary_sha256.len() != 64 || !binary_sha256.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(Error::invalid(
            "coverage requires capture-bound binary sha256",
        ));
    }
    let root: Value = serde_json::from_str(text)
        .map_err(|e| Error::new(ErrorKind::UnsupportedFormat, e.to_string()))?;
    let format_version = root
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if root.get("type").and_then(Value::as_str) != Some("llvm.coverage.json.export")
        || !["3.0.1", "3.1.0"].contains(&format_version.as_str())
    {
        return Err(Error::new(
            ErrorKind::UnsupportedFormat,
            format!(
                "only llvm coverage json export 3.0.1 and 3.1.0 are interpreted; got type={} version={}",
                root["type"], root["version"]
            ),
        ));
    }
    let mut records = Vec::new();
    let mut size = 0usize;
    let mut push = |id: String,
                    schema: &str,
                    function: Option<&str>,
                    location: Option<String>,
                    mut payload: Value|
     -> Result<()> {
        payload["format_version"] = format_version.clone().into();
        payload["phase"] = phase.into();
        payload["binary_sha256"] = binary_sha256.into();
        let record = Record {
            id: format!("{phase}-{id}"),
            schema: format!("native.llvm_coverage.{schema}"),
            schema_version: 1,
            subject: "target".into(),
            time: None,
            function: function.map(str::to_string),
            location,
            operation: None,
            payload,
        };
        let bytes = serde_json::to_vec(&record).map_err(|e| Error::invalid(e.to_string()))?;
        if bytes.len() > hunin_core::project::MAX_VALUE_BYTES {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "coverage record exceeds durable value limit",
            ));
        }
        size += bytes.len();
        if size > 64 * 1024 * 1024 || records.len() > 1_000_000 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "coverage extraction exceeds record budget",
            ));
        }
        records.push(record);
        Ok(())
    };
    push(
        "capture".into(),
        "capture",
        None,
        None,
        json!({
            "format": "llvm.coverage.json.export",
            "version": format_version,
            "producer": producer,
            "extra_top_level": fields_without(&root,&["type","version","data"])?
        }),
    )?;
    for (group, data) in array(&root, "data")?.iter().enumerate() {
        for (fi, function) in array(data, "functions")?.iter().enumerate() {
            let name = string(function, "name")?;
            uint(function, "count")?;
            let filenames = array(function, "filenames")?;
            if filenames.iter().any(|f| f.as_str().is_none()) {
                return Err(Error::invalid("coverage filename must be string"));
            }
            let parent = format!("g{group}-function-{fi}");
            let mut header = fields_without(function, &["regions", "branches", "mcdc_records"])?;
            header["function_id"] = format!("{phase}-{parent}").into();
            push(parent.clone(), "function", Some(name), None, header)?;
            for (i, value) in array(function, "regions")?.iter().enumerate() {
                let row = numeric_row(value, 8)?;
                let file_id = usize::try_from(row[5].as_u64().unwrap())
                    .map_err(|_| Error::invalid("coverage file id overflow"))?;
                let file = filenames
                    .get(file_id)
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::invalid("coverage region filename id missing"))?;
                push(
                    format!("{parent}-region-{i}"),
                    "region",
                    Some(name),
                    source_position(row, file)?,
                    json!({
                        "function_id": format!("{phase}-{parent}"),
                        "start_line": row[0],
                        "start_column": row[1],
                        "end_line": row[2],
                        "end_column": row[3],
                        "count": row[4],
                        "file_id": row[5],
                        "expanded_file_id": row[6],
                        "kind": row[7]
                    }),
                )?;
            }
            for (kind, schema) in [("branches", "branch"), ("mcdc_records", "mcdc")] {
                if let Some(values) = function.get(kind) {
                    for (i, value) in values
                        .as_array()
                        .ok_or_else(|| Error::invalid("coverage branch/mcdc list expected"))?
                        .iter()
                        .enumerate()
                    {
                        let mut payload = json!({"function_id": format!("{phase}-{parent}")});
                        payload["value"] = detail_value(kind, value)?;
                        push(
                            format!("{parent}-{kind}-{i}"),
                            schema,
                            Some(name),
                            None,
                            payload,
                        )?;
                    }
                }
            }
        }
        for (fi, file) in array(data, "files")?.iter().enumerate() {
            let filename = string(file, "filename")?;
            let parent = format!("g{group}-file-{fi}");
            let mut header = fields_without(
                file,
                &["segments", "branches", "mcdc_records", "expansions"],
            )?;
            header["file_id"] = format!("{phase}-{parent}").into();
            push(parent.clone(), "file", None, Some(filename.into()), header)?;
            for (kind, schema) in [
                ("segments", "segment"),
                ("branches", "file_branch"),
                ("mcdc_records", "file_mcdc"),
                ("expansions", "expansion"),
            ] {
                if let Some(values) = file.get(kind) {
                    for (i, value) in values
                        .as_array()
                        .ok_or_else(|| Error::invalid("coverage file-detail list expected"))?
                        .iter()
                        .enumerate()
                    {
                        let location = if kind == "segments" {
                            let row = value
                                .as_array()
                                .ok_or_else(|| Error::invalid("coverage segment tuple expected"))?;
                            if row.len() != 6
                                || row[..3].iter().any(|v| v.as_u64().is_none())
                                || row[3..].iter().any(|v| v.as_bool().is_none())
                            {
                                return Err(Error::new(
                                    ErrorKind::UnsupportedFormat,
                                    "unsupported coverage segment layout",
                                ));
                            }
                            source_position(row, filename)?
                        } else {
                            None
                        };
                        let mut payload = json!({"file_id": format!("{phase}-{parent}")});
                        payload["value"] = detail_value(kind, value)?;
                        push(
                            format!("{parent}-{kind}-{i}"),
                            schema,
                            None,
                            location,
                            payload,
                        )?;
                    }
                }
            }
        }
        push(
            format!("g{group}-totals"),
            "totals",
            None,
            None,
            fields_without(data, &["functions", "files"])?,
        )?;
    }
    if !records
        .iter()
        .any(|r| r.schema == "native.llvm_coverage.function")
    {
        return Err(Error::new(
            ErrorKind::CollectorFailure,
            "coverage export contains no instrumented functions",
        ));
    }
    Ok(CoverageSnapshot {
        format_version: format_version.clone(),
        binary_sha256: binary_sha256.into(),
        language,
        phase: phase.into(),
        producer: json!({
            "format": "llvm.coverage.json.export",
            "version": format_version,
            "toolchain": producer,
            "extra_top_level": fields_without(&root,&["type","version","data"])?
        }),
        records,
    })
}
