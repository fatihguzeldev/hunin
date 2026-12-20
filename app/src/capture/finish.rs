use super::{
    Backend, Capture, CaptureReport, backend::Extracted, check_cancelled, cleanup_area, evidence,
    native, retention::Retained,
};
use crate::Error;
use hunin_core::execution::ExecutionOutcome;
use serde_json::json;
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
