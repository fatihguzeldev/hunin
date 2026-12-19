use super::Capture;
use crate::Error;
use hunin_core::{
    control::{Controller, RequestId, RequestOutcome, RunIntent},
    execution::PreparedProcess,
    records::SourceHandle,
};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) struct CaptureFailure<'a> {
    pub(super) reason: &'a str,
    pub(super) input: Option<&'a Path>,
}

pub(crate) fn cleanup_area(
    area: &mut Option<tempfile::TempDir>,
    retained: &mut Option<PathBuf>,
    keep: bool,
) -> std::io::Result<()> {
    if let Some(area) = area.take() {
        *retained = Some(area.keep());
    }
    if !keep && let Some(path) = retained.as_ref() {
        match std::fs::remove_dir_all(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        *retained = None;
    }
    Ok(())
}

pub(super) fn abort_capture(
    controller: &Controller,
    request: &RequestId,
    generation: i64,
    process: Option<&mut PreparedProcess>,
    sources: &[SourceHandle],
    temporary: (&mut Option<tempfile::TempDir>, &mut Option<PathBuf>),
    failure: CaptureFailure<'_>,
) -> Result<RequestOutcome, Error> {
    let (area, retained_area) = temporary;
    let mut pending = false;
    if let Some(process) = process {
        let cancelled = process.cancel(Duration::from_millis(100), Duration::from_secs(2));
        pending = cancelled
            .as_ref()
            .map_or(true, |outcome| outcome.cleanup_pending);
        if pending {
            pending = !process.confirm_cleanup(Duration::ZERO).unwrap_or(false);
        }
    }
    let reason = failure.reason;
    let retain_inputs = failure.input.is_some_and(|path| {
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
    });
    let retained_for_retry = retain_inputs
        .then(|| {
            area.as_ref()
                .map(|area| area.path().to_owned())
                .or_else(|| retained_area.clone())
        })
        .flatten();
    let mut failures = Vec::new();
    let source_outcome = json!({
        "complete": false,
        "reason": reason,
        "cleanup_pending": pending,
        "durability_boundary": "previously committed structured records; no claim for unimported producer output",
        "temporary_area": retained_for_retry,
        "source_inputs_retained_for_retry": retain_inputs
    });
    for source in sources {
        if source.status().is_ok_and(|status| status.closed) {
            continue;
        }
        if let Err(error) = source.close(source_outcome.clone()) {
            failures.push(error.to_string());
        }
    }
    pending |= !failures.is_empty();
    if let Err(error) = cleanup_area(area, retained_area, pending || retain_inputs) {
        pending = true;
        failures.push(error.to_string());
    }
    if pending {
        controller.interrupted(request)?;
    }
    let result = json!({
        "error": reason,
        "application_outcome": "unknown",
        "collection_complete": false,
        "cleanup_pending": pending,
        "temporary_area": retained_area,
        "source_inputs_retained_for_retry": retain_inputs,
        "cleanup_errors": failures
    });
    let outcome = controller.complete(request, generation, false, result.clone())?;
    if outcome.state == "uncertain" && !pending {
        return Ok(controller.reconcile(request, result, true)?);
    }
    Ok(outcome)
}

impl Capture {
    pub(super) fn abort(&mut self, reason: &str) {
        self.backend.disarm();
        let sources = self.owned_sources();
        let _ = abort_capture(
            &self.controller,
            &self.request,
            self.generation,
            (!self.cleanup_confirmed).then_some(&mut self.process),
            &sources,
            (&mut self.area, &mut self.retained_area),
            CaptureFailure {
                reason,
                input: self
                    .backend
                    .profile_path()
                    .filter(|_| !self.import_complete),
            },
        );
        self.finalized = true;
    }

    pub fn cancel(&mut self, request: RequestId) -> Result<RequestOutcome, Error> {
        if self.controller.request_key(&request.id)? != request {
            return Err(Error::Invalid(
                "cancellation request is outside this project",
            ));
        }
        let accepted = self.controller.submit_known(
            &request.id,
            RunIntent::Cancel {
                run: self.code.run(),
                launch: self.request.clone(),
            },
        )?;
        let dispatched = if accepted.newly_accepted || accepted.outcome.state == "accepted" {
            self.controller.dispatch(&request)?
        } else if matches!(accepted.outcome.state.as_str(), "dispatched" | "uncertain") {
            accepted.outcome
        } else {
            return Ok(accepted.outcome);
        };
        let result = (|| {
            self.backend.disarm();
            let cleanup = self
                .process
                .cancel(Duration::from_millis(100), Duration::from_secs(2));
            let mut pending = !self
                .process
                .confirm_cleanup(Duration::ZERO)
                .unwrap_or(false);
            self.cleanup_confirmed = !pending;
            let retain_inputs = !self.import_complete
                && self.backend.profile_path().is_some_and(|path| {
                    std::fs::symlink_metadata(path)
                        .is_ok_and(|metadata| metadata.file_type().is_file())
                });
            let area_path = self
                .area
                .as_ref()
                .map(|area| area.path().to_owned())
                .or_else(|| self.retained_area.clone());
            let outcome = json!({
                "complete": false,
                "reason": "caller cancelled capture",
                "durability_boundary": "previously committed structured records only",
                "cleanup_pending": pending,
                "temporary_area": area_path,
                "source_inputs_retained_for_retry": retain_inputs
            });
            for source in self.owned_sources() {
                if !source.status()?.closed {
                    source.close(outcome.clone())?;
                }
            }
            let mut cleanup_errors = Vec::new();
            if let Err(error) = cleanup_area(
                &mut self.area,
                &mut self.retained_area,
                pending || retain_inputs,
            ) {
                pending = true;
                cleanup_errors.push(error.to_string());
            }
            if pending {
                self.controller.interrupted(&request)?;
            }
            let result = json!({
                "cancelled": true,
                "cleanup_pending": pending,
                "temporary_area": self.retained_area,
                "source_inputs_retained_for_retry": retain_inputs,
                "cleanup_errors": cleanup_errors,
                "process_error": cleanup.err().map(|error|error.to_string())
            });
            let mut outcome = self.controller.complete(
                &request,
                dispatched.generation,
                !pending,
                result.clone(),
            )?;
            if outcome.state == "uncertain" && !pending {
                outcome = self.controller.reconcile(&request, result, true)?;
            }
            if self.controller.lookup(&self.request)?.state == "uncertain" {
                self.controller.reconcile(
                    &self.request,
                    json!({
                        "cancel_request": request,
                        "target": self.target,
                        "temporary_area": self.retained_area
                    }),
                    !pending,
                )?;
            }
            self.finalized = true;
            Ok(outcome)
        })();
        if result.is_err() {
            let _ = self.controller.interrupted(&request);
        }
        result
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if !self.finalized {
            self.abort("capture ended without finalization");
        }
    }
}
