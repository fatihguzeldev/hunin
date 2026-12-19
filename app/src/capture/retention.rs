use super::{Capture, backend::Extracted, check_cancelled, delivery::ingest};
use crate::Error;
use hunin_core::{execution::ExecutionOutcome, query::RecordRef};
use hunin_runtimes::browser::BrowserStream;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) struct Retained {
    pub application: Value,
    pub application_reference: RecordRef,
    pub application_success: bool,
    pub code_records: usize,
    pub code_sources: Vec<String>,
    pub custom: Option<Value>,
    pub complete: bool,
}

impl Capture {
    pub(super) fn retain(
        &mut self,
        mut collection: Extracted,
        execution: &ExecutionOutcome,
    ) -> Result<Retained, Error> {
        let application_record = collection
            .records
            .iter()
            .find(|record| matches!(record.schema.as_str(), "prepared.report" | "native.exit"))
            .ok_or(Error::Invalid("missing application report"))?;
        let application = application_record.payload.clone();
        let application_reference = self.code.record_ref(&application_record.id);
        check_cancelled(&self.stop)?;
        let mut code_records = ingest(
            &self.code,
            collection.spill.as_mut(),
            &collection.records,
            "extraction",
            self.stop.as_deref(),
        )?;
        let mut code_sources = Vec::new();
        let mut capture_complete = collection.capture_complete;
        self.warnings.extend(collection.warnings);
        if !self.backend.is_browser() {
            code_sources.push(self.code.id().to_owned());
        }
        for stream in collection.streams {
            capture_complete &= stream.extraction.capture_complete;
            let (id, count) = self.retain_stream(stream)?;
            code_sources.push(id);
            code_records += count;
        }
        let application_success = execution.success && application["outcome"] == "completed";
        // ordinary sdk events retain their own coverage even if custom delivery fails.
        let mut closure = json!({
            "profile_import_complete":true,
            "supported_retention_complete": capture_complete,
            "extraction_metadata": collection.metadata,
            "application_success": application_success,
            "cleanup_pending": execution.cleanup_pending,
            "code_sources": code_sources
        });
        if !self.custom_schemas.is_empty() || collection.custom.is_some() {
            check_cancelled(&self.stop)?;
            let delivery = collection
                .custom
                .unwrap_or_else(|| Err(hunin_runtimes::Error("missing SDK custom delivery".into())))
                .and_then(|delivery| {
                    delivery.validate(&self.custom_schemas)?;
                    Ok(delivery)
                });
            match delivery {
                Ok(delivery) => {
                    let id = "sdk-custom-1";
                    self.code.append_batch(id, &delivery.records)?;
                    code_records += delivery.records.len();
                    closure["custom"] = json!({"delivery":id,"status":delivery.status()});
                    if !delivery.complete() {
                        self.warnings
                            .push("incomplete custom schemas, see per-schema status".into());
                        capture_complete = false;
                    }
                }
                Err(error) => {
                    closure["custom"] = json!({"error":error.to_string()});
                    self.warnings.push(error.to_string());
                    capture_complete = false;
                }
            }
        }
        closure["warnings"] = json!(self.warnings);
        let custom = closure.get("custom").cloned();
        self.code.close(closure)?;
        if collection.spill.is_some()
            && let Some(seal) = self.code.sealed_input(self.project.revision()?)?
        {
            seal.remove(&self.project)?;
        }
        for resource in &self.resources {
            resource.close()?;
        }
        self.import_complete = true;
        Ok(Retained {
            application,
            application_reference,
            application_success,
            code_records,
            code_sources,
            custom,
            complete: capture_complete,
        })
    }

    fn retain_stream(&mut self, mut stream: BrowserStream) -> Result<(String, usize), Error> {
        let target = stream.process_id.and_then(|pid| {
            self.resources
                .iter()
                .find(|resource| resource.instance.pid == pid && resource.final_instance_verified)
                .map(|resource| &resource.target)
        });
        let stream_id = format!(
            "{}-stream-{:x}",
            self.code.id(),
            Sha256::digest(stream.key.as_bytes())
        );
        let mut definition = stream.definition(&stream_id, target);
        let metadata = definition
            .metadata
            .as_object_mut()
            .ok_or(Error::Invalid("browser stream metadata must be an object"))?;
        metadata.insert(
            "parent_collection".into(),
            json!({"project":self.project.id(),"run":self.code.run().id,"source":self.code.id()}),
        );
        metadata.insert("reported_process_id".into(), json!(stream.process_id));
        metadata.insert(
            "process_binding".into(),
            json!(if target.is_some() {
                "matched continuously validated pre-work process instance"
            } else {
                "unavailable; no process or page CPU ownership inferred"
            }),
        );
        let source =
            self.project
                .register_capture_source(&self.code.run(), definition, &self.request)?;
        self.derived_sources.push(source.clone());
        source.ready(json!({
            "basis": "exported stream schema validated before ingestion",
            "capture_readiness_source": self.code.id(),
            "schema_available": "at source stop; no synthetic start timestamp"
        }))?;
        let count = ingest(
            &source,
            stream.extraction.spill.as_mut(),
            &stream.extraction.records,
            "extraction",
            self.stop.as_deref(),
        )?;
        self.warnings.extend(stream.extraction.warnings.clone());
        source.close(json!({
            "profile_import_complete":true,
            "supported_retention_complete": stream.extraction.capture_complete,
            "warnings": stream.extraction.warnings,
            "extraction_metadata": stream.extraction.metadata,
            "parent_collection_source": self.code.id()
        }))?;
        if stream.extraction.spill.is_some()
            && let Some(seal) = source.sealed_input(self.project.revision()?)?
        {
            seal.remove(&self.project)?;
        }
        Ok((stream_id, count))
    }
}
