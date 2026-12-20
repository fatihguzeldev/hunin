mod cdp;
mod collection;
mod export;
mod gecko;
mod launch;
pub mod maps;
pub mod safari;

pub use collection::collection_schemas;
pub use launch::{BrowserTargets, PreparedBrowser, prepare};

use hunin_core::{project::TargetRef, records::SourceDefinition};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Error, Extraction, Limits, Result, artifact::bounded_file, record};
use collection::collect;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserKind {
    Chromium,
    Firefox,
    #[cfg(target_os = "macos")]
    Safari,
}

pub struct BrowserStream {
    pub key: String,
    pub process_id: Option<u32>,
    pub extraction: Extraction,
    interpretation: &'static str,
    scratch: Option<std::path::PathBuf>,
}
pub struct BrowserExtraction {
    pub collection: Extraction,
    pub streams: Vec<BrowserStream>,
}

impl BrowserStream {
    pub fn definition(&self, id: &str, target: Option<&TargetRef>) -> SourceDefinition {
        SourceDefinition {
            id: id.into(),
            target: target.cloned(),
            schemas: self.extraction.schemas.clone(),
            clocks: self.extraction.clocks.clone(),
            interpretation: self.interpretation.into(),
            metadata: self.extraction.metadata.clone(),
        }
    }
}

impl PreparedBrowser {
    pub fn definition(&self, id: &str, target: &TargetRef) -> SourceDefinition {
        let method = match self.kind {
            BrowserKind::Chromium | BrowserKind::Firefox => "browser profiler",
            #[cfg(target_os = "macos")]
            BrowserKind::Safari => "compiler-inserted function observation",
        };
        SourceDefinition {
            id: id.into(),
            target: Some(target.clone()),
            schemas: {
                let mut schemas = collection_schemas();
                if self.sdk_output {
                    schemas.push(crate::sdk::event_schema());
                }
                schemas
            },
            clocks: vec![],
            interpretation: "browser-collection-v2".into(),
            metadata: json!({
                "method": method,
                "kind": format!("{:?}",self.kind),
                "stream_registration": "source-specific streams are declared before durable extraction; data may become available only at source stop"
            }),
        }
    }
    pub fn extract(&self, subject: &str, limits: Limits) -> Result<BrowserExtraction> {
        let bytes = bounded_file(
            &self.profile_path,
            limits.max_input_bytes.min(16 * 1024 * 1024),
        )?;
        let body: Value = serde_json::from_slice(&bytes).map_err(|e| Error(e.to_string()))?;
        let report_bytes = bounded_file(
            &self.report_path,
            limits.max_input_bytes.min(16 * 1024 * 1024),
        )?;
        let mut report: Value =
            serde_json::from_slice(&report_bytes).map_err(|e| Error(e.to_string()))?;
        let area = self
            .profile_path
            .parent()
            .ok_or_else(|| Error("missing browser area".into()))?;
        if serde_json::from_value::<BrowserKind>(body["kind"].clone()).ok() != Some(self.kind) {
            return Err(Error("unexpected browser collector".into()));
        }
        if body["notStarted"] == true {
            if !matches!(
                report["outcome"].as_str(),
                Some("stopped_before_work" | "application_failed")
            ) || !report["workStartNs"].is_null()
                || !report["workEndNs"].is_null()
            {
                return Err(Error(
                    "browser report conflicts with unstarted profile".into(),
                ));
            }
            let mut collection =
                Extraction::new(limits, json!({"interpretation":"browser-collection-v2"}));
            collection.schemas = collection_schemas();
            if self.sdk_output {
                collection.schemas.push(crate::sdk::event_schema());
            }
            collection.capture_complete = false;
            collection
                .warnings
                .push("browser workload did not start".into());
            collection.push(record(
                "prepared-report".into(),
                "prepared.report",
                subject,
                report,
            ))?;
            return Ok(BrowserExtraction {
                collection,
                streams: vec![],
            });
        }
        let tables = if self.kind == BrowserKind::Firefox && body.get("profileFile").is_some() {
            Some(export::decode(area, &body, "gecko.json", limits, |file| {
                gecko::Tables::read(file, area)
            })?)
        } else {
            None
        };
        let (kind, collection) = if self.sdk_output {
            let (kind, mut collection) = collect(&body, subject, limits, None, tables.as_ref())?;
            collection.schemas.push(crate::sdk::event_schema());
            crate::sdk::project_output(&report_bytes, subject, &mut report, &mut collection)?;
            collection.push(record(
                "prepared-report".into(),
                "prepared.report",
                subject,
                report,
            ))?;
            (kind, collection)
        } else {
            collect(&body, subject, limits, Some(report), tables.as_ref())?
        };
        extract_streams(
            kind,
            &body,
            subject,
            collection,
            tables.as_ref(),
            Some(area),
        )
    }
}

pub fn extract(
    body: &Value,
    subject: &str,
    limits: Limits,
    report: Option<Value>,
) -> Result<BrowserExtraction> {
    let (kind, collection) = collect(body, subject, limits, report, None)?;
    extract_streams(kind, body, subject, collection, None, None)
}

fn extract_streams(
    kind: &str,
    body: &Value,
    subject: &str,
    collection: Extraction,
    tables: Option<&gecko::Tables<'_>>,
    area: Option<&std::path::Path>,
) -> Result<BrowserExtraction> {
    let remaining_limits = remaining_after(&collection)?;
    let streams = match kind {
        "chromium" => cdp::extract(body, remaining_limits, area)?,
        "firefox" => gecko::extract(
            tables.map_or(&body["profile"], |t| &t.profile),
            subject,
            remaining_limits,
            tables,
        )?,
        "safari" => vec![BrowserStream {
            key: "instrumented-calls".into(),
            scratch: area.map(Into::into),
            process_id: None,
            interpretation: "browser-safari-instrument-v1",
            extraction: if body.get("profileFile").is_some() {
                let area = area.ok_or_else(|| Error("missing safari scratch".into()))?;
                let doc = export::decode(area, body, "safari.json", remaining_limits, |file| {
                    crate::profile::Document::file(file, area, &["events"])
                })?;
                safari::extract_doc(doc, subject, remaining_limits)?
            } else {
                safari::extract(
                    &serde_json::to_vec(&body["profile"]).map_err(|e| Error(e.to_string()))?,
                    subject,
                    remaining_limits,
                )?
            },
        }],
        _ => return Err(Error("unsupported browser source kind".into())),
    };
    Ok(BrowserExtraction {
        collection,
        streams,
    })
}

fn remaining_after(part: &Extraction) -> Result<Limits> {
    let mut remaining = part.limits;
    remaining.max_records = remaining
        .max_records
        .checked_sub(part.record_count())
        .ok_or_else(|| Error("browser streams exceed record budget".into()))?;
    remaining.max_output_bytes = remaining
        .max_output_bytes
        .checked_sub(part.output_bytes)
        .ok_or_else(|| Error("browser streams exceed output budget".into()))?;
    Ok(remaining)
}

// read the immutable committed prefix before the bounded in-memory tail.
fn visit(
    extraction: &mut Extraction,
    mut f: impl FnMut(&hunin_core::records::Record) -> Result<()>,
) -> Result<()> {
    if let Some(spill) = extraction.spill.as_mut() {
        spill
            .visit(|row| f(&row).map_err(std::io::Error::other))
            .map_err(|e| Error(e.to_string()))?;
    }
    for row in &extraction.records {
        f(row)?;
    }
    Ok(())
}
