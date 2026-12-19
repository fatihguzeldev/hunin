use super::{CoverageSnapshot, Language, reader::Reader};
use crate::native::recording::RecordBuffer;
use crate::process::{Error, ErrorKind, Result};
use hunin_core::records::Record;
use serde_json::{Value, json};
use std::io::{Cursor, Read, Seek};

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
    if text.len() > 64 * 1024 * 1024 {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "in-memory coverage input exceeds budget",
        ));
    }
    let mut rows = RecordBuffer::default();
    let mut snapshot = decode(
        Cursor::new(text.as_bytes()),
        binary_sha256,
        language,
        phase,
        producer,
        &mut |row| rows.push(row),
    )?;
    snapshot.records = rows.finish();
    Ok(snapshot)
}

pub(super) fn decode(
    input: impl Read + Seek,
    binary_sha256: &str,
    language: Language,
    phase: &str,
    producer: Value,
    rows: &mut dyn FnMut(Record) -> Result<()>,
) -> Result<CoverageSnapshot> {
    if phase.is_empty()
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
    let mut reader = Reader::new(input);
    let document = reader.object(&["data"])?;
    reader.end()?;
    let root = &document.header;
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
    let mut export = Export {
        version: &format_version,
        phase,
        binary_sha256,
        records: rows,
    };
    let mut extra = root.clone();
    let fields = extra.as_object_mut().unwrap();
    fields.remove("type");
    fields.remove("version");
    export.push(
        "capture".into(),
        "capture",
        None,
        None,
        json!({
            "format": "llvm.coverage.json.export",
            "version": format_version,
            "producer": producer,
            "extra_top_level": extra
        }),
    )?;
    let mut found = false;
    reader.rows(&document, "data", true, |group, r| {
        let data = r.object(&["functions", "files"])?;
        r.rows(&data, "functions", true, |fi, r| {
            found = true;
            export.function(format!("g{group}-function-{fi}"), r)
        })?;
        r.rows(&data, "files", true, |fi, r| {
            export.file(format!("g{group}-file-{fi}"), r)
        })?;
        export.push(
            format!("g{group}-totals"),
            "totals",
            None,
            None,
            data.header,
        )
    })?;
    if !found {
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
            "extra_top_level": extra
        }),
        records: vec![],
    })
}

struct Export<'a> {
    version: &'a str,
    phase: &'a str,
    binary_sha256: &'a str,
    records: &'a mut dyn FnMut(Record) -> Result<()>,
}

impl Export<'_> {
    fn push(
        &mut self,
        id: String,
        schema: &str,
        function: Option<&str>,
        location: Option<String>,
        mut payload: Value,
    ) -> Result<()> {
        payload["format_version"] = self.version.into();
        payload["phase"] = self.phase.into();
        payload["binary_sha256"] = self.binary_sha256.into();
        let record = Record {
            id: format!("{}-{id}", self.phase),
            schema: format!("native.llvm_coverage.{schema}"),
            schema_version: 1,
            subject: "target".into(),
            time: None,
            function: function.map(str::to_string),
            location,
            operation: None,
            payload,
        };
        (self.records)(record)
    }

    fn function<R: Read + Seek>(&mut self, parent: String, reader: &mut Reader<R>) -> Result<()> {
        let table = reader.object(&["regions", "branches", "mcdc_records"])?;
        let function = &table.header;
        let full_id = format!("{}-{parent}", self.phase);
        let name = string(function, "name")?;
        uint(function, "count")?;
        let filenames = array(function, "filenames")?;
        if filenames.iter().any(|f| f.as_str().is_none()) {
            return Err(Error::invalid("coverage filename must be string"));
        }
        let mut header = function.clone();
        header["function_id"] = json!(full_id);
        self.push(parent.clone(), "function", Some(name), None, header)?;
        reader.rows(&table, "regions", true, |i, r| {
            let value = r.value()?;
            let row = numeric_row(&value, 8)?;
            let file_id = usize::try_from(row[5].as_u64().unwrap())
                .map_err(|_| Error::invalid("coverage file id overflow"))?;
            let file = filenames
                .get(file_id)
                .and_then(Value::as_str)
                .ok_or_else(|| Error::invalid("coverage region filename id missing"))?;
            self.push(
                format!("{parent}-region-{i}"),
                "region",
                Some(name),
                source_position(row, file)?,
                json!({
                    "function_id": full_id,
                    "start_line": row[0],
                    "start_column": row[1],
                    "end_line": row[2],
                    "end_column": row[3],
                    "count": row[4],
                    "file_id": row[5],
                    "expanded_file_id": row[6],
                    "kind": row[7]
                }),
            )
        })?;
        for (kind, schema) in [("branches", "branch"), ("mcdc_records", "mcdc")] {
            reader.rows(&table, kind, false, |i, r| {
                let value = &r.value()?;
                let mut payload = json!({"function_id": full_id});
                payload["value"] = detail_value(kind, value)?;
                self.push(
                    format!("{parent}-{kind}-{i}"),
                    schema,
                    Some(name),
                    None,
                    payload,
                )
            })?;
        }
        Ok(())
    }

    fn file<R: Read + Seek>(&mut self, parent: String, reader: &mut Reader<R>) -> Result<()> {
        let table = reader.object(&["segments", "branches", "mcdc_records", "expansions"])?;
        let file = &table.header;
        let full_id = format!("{}-{parent}", self.phase);
        let filename = string(file, "filename")?;
        let mut header = file.clone();
        header["file_id"] = json!(full_id);
        self.push(parent.clone(), "file", None, Some(filename.into()), header)?;
        for (kind, schema) in [
            ("segments", "segment"),
            ("branches", "file_branch"),
            ("mcdc_records", "file_mcdc"),
            ("expansions", "expansion"),
        ] {
            reader.rows(&table, kind, false, |i, r| {
                let value = &r.value()?;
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
                let mut payload = json!({"file_id": full_id});
                payload["value"] = detail_value(kind, value)?;
                self.push(
                    format!("{parent}-{kind}-{i}"),
                    schema,
                    None,
                    location,
                    payload,
                )
            })?;
        }
        Ok(())
    }
}

#[test]
fn regional_counts_survive_rewinding_past_the_reader_window() {
    let mut input = String::from(r#"{"data":[{"files":[],"functions":[{"regions":["#);
    for i in 0..8192 {
        if i != 0 {
            input.push(',');
        }
        input.push_str("[1,1,1,2,18446744073709551615,0,0,0]");
    }
    input.push_str(r#"],"name":"render","count":1,"filenames":["a.c"]}]}],"version":"3.1.0","type":"llvm.coverage.json.export"}"#);
    let mut seen = 0;
    let mut sink = |row: Record| {
        if row.schema == "native.llvm_coverage.region" {
            assert_eq!(row.id, format!("before-g0-function-0-region-{seen}"));
            assert_eq!(row.payload["count"].as_u64(), Some(u64::MAX));
            assert_eq!(row.location.as_deref(), Some("a.c:1"));
            seen += 1;
        }
        Ok(())
    };
    let snapshot = decode(
        Cursor::new(input.as_bytes()),
        &"a".repeat(64),
        Language::C,
        "before",
        json!({}),
        &mut sink,
    )
    .unwrap();
    assert!(snapshot.records.is_empty());
    assert_eq!(seen, 8192);
    input.pop();
    assert!(
        decode(
            Cursor::new(input.as_bytes()),
            &"a".repeat(64),
            Language::C,
            "before",
            json!({}),
            &mut |_| Ok(())
        )
        .is_err()
    );
}
