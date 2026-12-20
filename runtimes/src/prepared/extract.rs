use serde_json::{Value, json};

use super::{PreparedRuntime, RuntimeKind};
use crate::{
    Error, Extraction, Limits, Result, artifact::bounded_file, clr, jfr, php, pprof, python,
    record, ruby, v8,
};

impl PreparedRuntime {
    pub fn extract(&self, subject: &str, limits: Limits) -> Result<Extraction> {
        let area = self
            .profile_path
            .parent()
            .ok_or_else(|| Error("missing profile area".into()))?;
        let streaming = limits.max_input_bytes == usize::MAX;
        let mut export = streaming
            .then(|| crate::open_regular(&self.profile_path).map(crate::Export::new))
            .transpose()?;
        let mut document = |keys: &[&str]| {
            if let Some(reader) = &mut export {
                crate::profile::Document::file(reader, area, keys)
            } else {
                crate::profile::Document::bytes(
                    &bounded_file(&self.profile_path, limits.max_input_bytes)?,
                    limits,
                )
            }
        };
        let report_bytes = bounded_file(
            &self.report_path,
            limits
                .max_input_bytes
                .min(Limits::default().max_input_bytes),
        )?;
        let mut report: Value =
            serde_json::from_slice(&report_bytes).map_err(|e| Error(e.to_string()))?;
        if !report["outcome"].is_string() {
            return Err(Error("prepared report has no application outcome".into()));
        }
        let mut extraction = match self.kind {
            RuntimeKind::Node | RuntimeKind::Deno | RuntimeKind::Bun => {
                let runtime = &report["runtime"];
                let matches = match self.kind {
                    RuntimeKind::Node => {
                        runtime["node"].is_string()
                            && runtime["deno"].is_null()
                            && runtime["bun"].is_null()
                    }
                    RuntimeKind::Deno => runtime["deno"].is_string(),
                    RuntimeKind::Bun => runtime["bun"].is_string(),
                    _ => unreachable!(),
                };
                if !matches {
                    return Err(Error(
                        "actual runtime does not match requested support".into(),
                    ));
                }
                v8::extract_doc(
                    document(&["nodes", "samples", "timeDeltas"])?,
                    subject,
                    limits,
                )?
            }
            RuntimeKind::CPython | RuntimeKind::PyPy => {
                let doc = document(&["functions"])?;
                if doc.fields.get("runtime").and_then(Value::as_str)
                    != Some(self.kind.python_name())
                {
                    return Err(Error(
                        "actual python implementation differs from request".into(),
                    ));
                }
                python::extract_doc(doc, subject, limits)?
            }
            RuntimeKind::CRuby => ruby::extract_doc(document(&["events"])?, subject, limits)?,
            RuntimeKind::HotSpot => jfr::extract_doc(document(&["samples"])?, subject, limits)?,
            RuntimeKind::Go if streaming => pprof::extract_reader(
                std::io::BufReader::new(export.as_mut().expect("streaming export")),
                subject,
                limits,
                Some(area),
            )?,
            RuntimeKind::Go => pprof::extract(
                &bounded_file(&self.profile_path, limits.max_input_bytes)?,
                subject,
                limits,
            )?,
            RuntimeKind::PHP if streaming => php::extract_reader(
                std::io::BufReader::new(export.as_mut().expect("streaming export")),
                subject,
                limits,
                Some(area),
                report["work_helper"].as_str(),
            )?,
            RuntimeKind::PHP => php::extract_reader(
                bounded_file(&self.profile_path, limits.max_input_bytes)?.as_slice(),
                subject,
                limits,
                None,
                report["work_helper"].as_str(),
            )?,
            RuntimeKind::CoreCLR => clr::extract_doc(
                document(&["frames", "stacks", "events"])?,
                subject,
                limits,
                Some(&report),
            )?,
        };
        if let Some(file) = export {
            let (bytes, sha256) = file.finish()?;
            extraction.metadata["profile_export"] = json!({"bytes": bytes,"sha256":sha256});
        }
        extraction.schemas = self.schemas();
        if self.kind == RuntimeKind::Node
            && self.observes_requests()
            && let Some(http) = report.get_mut("http").and_then(Value::as_object_mut)
        {
            let rows = http
                .remove("requests")
                .ok_or_else(|| Error("missing http observations".into()))?;
            let Value::Array(rows) = rows else {
                return Err(Error("invalid http observations".into()));
            };
            http.insert("retained_requests".into(), json!(rows.len()));
            if http["dropped_requests"].as_u64() != Some(0)
                || rows
                    .iter()
                    .any(|row| row["dropped_calls"].as_u64() != Some(0) || row["complete"] != true)
            {
                extraction.capture_complete = false;
                extraction.warnings.push(
                    "http observations incomplete: check dropped requests, calls and unfinished responses".into(),
                );
            }
            for row in rows {
                let id = row["id"]
                    .as_u64()
                    .ok_or_else(|| Error("missing http request id".into()))?;
                let mut entry = record(format!("http:{id}"), "node.http.request", subject, row);
                entry.operation = Some(entry.id.clone());
                extraction.push(entry)?;
            }
        }
        if self.sdk_output {
            crate::sdk::project_output(&report_bytes, subject, &mut report, &mut extraction)?;
        }
        extraction.push(record(
            "prepared-report".into(),
            "prepared.report",
            subject,
            report,
        ))?;
        Ok(extraction)
    }
}
