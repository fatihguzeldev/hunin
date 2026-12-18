use super::{
    Backend, Capture, CaptureReport, check_cancelled, cleanup_area, evidence, native, publish,
};
use crate::Error;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

impl Capture {
    pub fn finish(self, timeout: Duration) -> Result<CaptureReport, Error> {
        self.finish_for(timeout, None)
    }
    pub fn finish_for(
        mut self,
        timeout: Duration,
        function: Option<&str>,
    ) -> Result<CaptureReport, Error> {
        let result = self.finish_inner(timeout, function);
        if let Err(error) = &result {
            self.abort(&error.to_string());
        }
        result
    }

    pub(crate) fn work_complete(&mut self) -> Result<bool, Error> {
        if self.process.work_complete()? {
            return Ok(true);
        }
        if !matches!(self.backend, Backend::Native(_))
            && self.backend.profile_path().is_some_and(|path| {
                std::fs::metadata(path).is_ok_and(|metadata| metadata.len() > 16 * 1024 * 1024)
            })
        {
            return Err(Error::Invalid(
                "runtime recording exceeds extraction input budget",
            ));
        }
        Ok(false)
    }

    fn finish_inner(
        &mut self,
        timeout: Duration,
        function: Option<&str>,
    ) -> Result<CaptureReport, Error> {
        if !self.released {
            return Err(Error::Invalid("capture has not released the workload"));
        }
        let until = Instant::now()
            .checked_add(timeout)
            .ok_or(Error::Invalid("invalid capture deadline"))?;
        loop {
            check_cancelled(&self.stop)?;
            if self.work_complete()? {
                break;
            }
            if Instant::now() >= until {
                return Err(Error::Invalid("work completion deadline exceeded"));
            }
            self.sample()?;
            if self.process.wait_for_work(
                Duration::from_millis(50).min(until.saturating_duration_since(Instant::now())),
            )? {
                break;
            }
        }
        self.sample()?;
        let subject = if self.backend.is_browser() {
            format!("collection:{}", self.code.id())
        } else {
            self.target.id.clone()
        };
        if Instant::now() >= until {
            return Err(Error::Invalid(
                "capture deadline exceeded before extraction",
            ));
        }
        let mut finish_process = || -> Result<_, Error> {
            self.process.finish()?;
            let execution = self.process.wait(
                Duration::from_secs(5).min(until.saturating_duration_since(Instant::now())),
            )?;
            self.cleanup_confirmed = !execution.cleanup_pending;
            Ok(execution)
        };
        let (collection, execution) = if matches!(self.backend, Backend::Native(_)) {
            // Sample the final counters or stop the sampler while the target is held.
            let mut collection = self.backend.extract(&subject)?;
            let execution = finish_process()?;
            collection
                .records
                .push(native::exit_record(&subject, &execution));
            (collection, execution)
        } else {
            let execution = finish_process()?;
            if Instant::now() >= until {
                return Err(Error::Invalid(
                    "capture deadline exceeded before extraction",
                ));
            }
            (self.backend.extract(&subject)?, execution)
        };
        let quality = evidence::summarize(&self.backend, &collection, function);
        let application_record = collection
            .records
            .iter()
            .find(|record| matches!(record.schema.as_str(), "prepared.report" | "native.exit"))
            .ok_or(Error::Invalid("missing application report"))?;
        let application = application_record.payload.clone();
        let application_reference = self.code.record_ref(&application_record.id);
        check_cancelled(&self.stop)?;
        let mut code_records = publish(&self.code, &collection.records, "extraction", until)?;
        let mut code_sources = Vec::new();
        let mut capture_complete = collection.capture_complete;
        self.warnings.extend(collection.warnings.clone());
        if !self.backend.is_browser() {
            code_sources.push(self.code.id().to_owned());
        }
        for stream in collection.streams {
            let target = stream.process_id.and_then(|pid| {
                self.resources
                    .iter()
                    .find(|resource| {
                        resource.instance.pid == pid && resource.final_instance_verified
                    })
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
            metadata.insert("parent_collection".into(),json!({"project":self.project.id(),"run":self.code.run().id,"source":self.code.id()}));
            metadata.insert("reported_process_id".into(), json!(stream.process_id));
            metadata.insert(
                "process_binding".into(),
                json!(if target.is_some() {
                    "matched continuously validated pre-work process instance"
                } else {
                    "unavailable; no process or page CPU ownership inferred"
                }),
            );
            let source = self.project.register_capture_source(
                &self.code.run(),
                definition,
                &self.request,
            )?;
            self.derived_sources.push(source.clone());
            source.ready(json!({"basis":"exported stream schema validated before ingestion","capture_readiness_source":self.code.id(),"schema_available":"at source stop; no synthetic start timestamp"}))?;
            code_records += publish(&source, &stream.extraction.records, "extraction", until)?;
            capture_complete &= stream.extraction.capture_complete;
            self.warnings.extend(stream.extraction.warnings.clone());
            source.close(json!({"supported_retention_complete":stream.extraction.capture_complete,"warnings":stream.extraction.warnings,"extraction_metadata":stream.extraction.metadata,"parent_collection_source":self.code.id()}))?;
            code_sources.push(source.id().to_owned());
        }
        let application_success = execution.success && application["outcome"] == "completed";
        let mut closure = json!({"supported_retention_complete":capture_complete,"extraction_metadata":collection.metadata,"application_success":application_success,"cleanup_pending":execution.cleanup_pending,"code_sources":code_sources});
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
        for resource in &self.resources {
            resource.close()?;
        }
        self.import_complete = true;
        let collection_complete = capture_complete
            && self.population_complete
            && self.resources.iter().all(|resource| resource.complete)
            && self.cleanup_confirmed;
        let cpu_ns = self.resources.iter().try_fold(0_u64, |sum, resource| {
            sum.checked_add(resource.cpu_ns()?)
                .ok_or(Error::Invalid("process population cpu sum overflow"))
        })?;
        let elapsed = execution
            .measured_elapsed
            .unwrap_or(execution.elapsed)
            .as_nanos()
            .to_string();
        let targets = self
            .resources
            .iter()
            .map(|resource| resource.target.clone())
            .collect::<Vec<_>>();
        let resource_sources = self
            .resources
            .iter()
            .map(|resource| resource.source.id().to_owned())
            .collect::<Vec<_>>();
        cleanup_area(
            &mut self.area,
            &mut self.retained_area,
            !self.cleanup_confirmed,
        )?;
        if execution.cleanup_pending {
            self.controller.interrupted(&self.request)?;
        }
        let (cpu_scope, elapsed_scope) = if matches!(self.backend, Backend::Native(_)) {
            (
                "target process user and system counter delta from pre-release acquisition to held completion acquisition; all threads excluding children",
                "controller release to native workload completion acknowledgment; excludes observer finalization and held process exit",
            )
        } else {
            (
                "sum of explicit pre-work process instances, all threads excluding children; no implicit operation/page ownership",
                "controller release to helper completion acknowledgment, including producer drain/export and excluding final held exit",
            )
        };
        let mut result = json!({"application_success":application_success,"application_report":application_reference,"collection_complete":collection_complete,"target":self.target,"targets":targets,"collection_source":self.code.id(),"resource_sources":resource_sources,"code_sources":code_sources,"cpu_ns":cpu_ns.to_string(),"cpu_scope":cpu_scope,"elapsed_ns":elapsed,"elapsed_scope":elapsed_scope,"cleanup_pending":execution.cleanup_pending,"temporary_area":self.retained_area,"source_inputs_retained_for_retry":false});
        if let Some(custom) = custom {
            result["custom"] = custom;
        }
        if let Some(quality) = quality {
            result["evidence_quality"] = quality;
        }
        let outcome = self.controller.complete(
            &self.request,
            self.generation,
            application_success && collection_complete,
            result,
        )?;
        self.finalized = true;
        Ok(CaptureReport {
            request: outcome,
            target: self.target.clone(),
            targets,
            collection_source: self.code.id().into(),
            resource_sources,
            code_sources,
            application,
            elapsed_ns: elapsed,
            cpu_ns: cpu_ns.to_string(),
            collection_complete,
            application_success,
            resource_observations: self
                .resources
                .iter()
                .map(|resource| resource.snapshots)
                .sum(),
            code_records,
            warnings: self.warnings.clone(),
        })
    }
}
