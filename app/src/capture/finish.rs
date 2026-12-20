use super::{
    Backend, Capture, CaptureReport, backend::Extracted, check_cancelled, cleanup_area, evidence,
    native, retention::Retained,
};
use crate::Error;
use hunin_core::execution::{ExecutionBoundary, ExecutionOutcome};
use hunin_runtimes::{RuntimeKind, prepared::javascript_elapsed_ns};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

impl Backend {
    fn elapsed(&self, report: &Value, controller_ns: Option<u64>) -> (Option<u64>, &'static str) {
        match self {
            Self::Native(_) => (
                controller_ns,
                "controller release through native work completion signal",
            ),
            Self::Probe(_) => (
                report["duration_ns"].as_u64(),
                "sdk callback through return",
            ),
            Self::Browser(_) => (
                javascript_elapsed_ns(report),
                "page run through promise settlement",
            ),
            Self::Runtime(runtime) => {
                let scope = if runtime.sdk_output {
                    "sdk callback through return"
                } else if runtime.kind == RuntimeKind::Go {
                    "run through return after package initialization"
                } else {
                    "workload load through completion"
                };
                (runtime.kind.work_elapsed_ns(report), scope)
            }
        }
    }
}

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
        self.process.work_complete().map_err(Into::into)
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
        self.wait_for_work(until)?;
        let finalizing = Instant::now();
        let (mut collection, execution) = self.extract(finalizing + Duration::from_secs(60))?;
        check_cancelled(&self.stop)?;
        let quality = evidence::summarize(&self.backend, &mut collection, function, &self.stop)?;
        let Retained {
            application_reference,
            application,
            application_success,
            code_records,
            code_sources,
            custom,
            complete: capture_complete,
        } = self.retain(collection, &execution)?;
        let collection_complete = capture_complete
            && self.population_complete
            && self.resources.iter().all(|resource| resource.complete)
            && self.cleanup_confirmed;
        let cpu_ns = self.resources.iter().try_fold(0_u64, |sum, resource| {
            sum.checked_add(resource.cpu_ns()?)
                .ok_or(Error::Invalid("process population cpu sum overflow"))
        })?;
        let controller_ns = match execution.measurement_end {
            Some(ExecutionBoundary::CompletionAcknowledgment) => execution
                .measured_elapsed
                .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok()),
            _ => None,
        };
        let (elapsed, elapsed_scope) = self.backend.elapsed(&application, controller_ns);
        if elapsed.is_none() {
            self.warnings
                .push("capture elapsed unavailable: missing or invalid workload interval".into());
        }
        let elapsed = elapsed.map(|ns| ns.to_string());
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
        let cpu_scope = if matches!(self.backend, Backend::Native(_)) {
            "target process counters from pre-release acquisition to held completion, all threads excluding children"
        } else {
            "selected process counters from pre-release acquisition to held completion, including profiler overhead and export, excluding children outside the selection"
        };
        super::bound_warnings(&mut self.warnings);
        let mut result = json!({
            "preparation":self.timing,
            "finalization_ms":finalizing.elapsed().as_millis(),
            "memory_grant_mib": self.grant.mib(),
            "application_success": application_success,
            "application_report": application_reference,
            "collection_complete": collection_complete,
            "warnings": self.warnings,
            "target": self.target,
            "targets": targets,
            "collection_source": self.code.id(),
            "resource_sources": resource_sources,
            "code_sources": code_sources,
            "cpu_ns": cpu_ns.to_string(),
            "cpu_scope": cpu_scope,
            "elapsed_ns": elapsed,
            "elapsed_scope": elapsed_scope,
            "controller_elapsed_ns": controller_ns.map(|ns| ns.to_string()),
            "cleanup_pending": execution.cleanup_pending,
            "temporary_area": self.retained_area,
            "source_inputs_retained_for_retry": false
        });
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
            warnings: std::mem::take(&mut self.warnings),
        })
    }

    fn wait_for_work(&mut self, until: Instant) -> Result<(), Error> {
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
        if self.process.completed_at().is_some_and(|at| at > until) {
            return Err(Error::Invalid("work completion deadline exceeded"));
        }
        self.sample()
    }

    fn extract(&mut self, until: Instant) -> Result<(Extracted, ExecutionOutcome), Error> {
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
        if matches!(self.backend, Backend::Native(_)) {
            // sample the final counters or stop the sampler while the target is held.
            let mut collection = self.backend.extract(&subject)?;
            let execution = finish_process()?;
            collection
                .records
                .push(native::exit_record(&subject, &execution));
            Ok((collection, execution))
        } else {
            let execution = finish_process()?;
            if Instant::now() >= until {
                return Err(Error::Invalid(
                    "capture deadline exceeded before extraction",
                ));
            }
            Ok((self.backend.extract(&subject)?, execution))
        }
    }
}
