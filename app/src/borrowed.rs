//! Foreground observation of one existing process. The host keeps the observation
//! alive across client disconnects. Losing the owner ends collection, never the target.
use crate::Error;
use hunin_core::{
    control::{Controller, NewRun, RequestOutcome, RunIntent, RunRequest, Submission},
    project::{Project, ProjectBinding, TargetRef},
    records::SourceHandle,
};
pub use hunin_platforms::{ProcessInstance, ResourceSnapshot, discover_processes, inspect_process};
use hunin_platforms::{native::control::BorrowedProcess, process::AcquisitionWindow, recording};
use serde_json::json;

const SCOPE: &str =
    "one borrowed process, all threads excluding children, requested snapshots only";
const CODE: &str = "unavailable on borrowed targets, use a prepared launch for code profiling";

pub enum BeginObservation {
    Started(Box<Observation>),
    Existing(Box<RequestOutcome>),
}

pub struct Observation {
    controller: Controller,
    attachment: RequestOutcome,
    process: BorrowedProcess,
    target: TargetRef,
    source: SourceHandle,
    first: AcquisitionWindow,
    last: AcquisitionWindow,
    count: usize,
    ended: bool,
}

/// Supply the exact discovered instance and the original key on retry. The first
/// acquisition is committed before the caller receives a live observation.
pub fn begin(
    project: &Project,
    binding: ProjectBinding,
    request_id: String,
    run: NewRun,
    instance: ProcessInstance,
) -> Result<BeginObservation, Error> {
    let controller = Controller::new(project.clone());
    let submission = controller.submit(RunRequest {
        project: binding,
        request_id: Some(request_id),
        intent: RunIntent::Attach {
            run,
            arguments: json!({
                "borrowed_resources":1, "instance":serde_json::to_value(&instance)?,
                "ownership":"borrowed", "scope":SCOPE, "code_profile":CODE,
            }),
        },
    })?;
    let Submission::Accepted(accepted) = submission else {
        unreachable!("request id supplied")
    };
    if !accepted.newly_accepted {
        return Ok(BeginObservation::Existing(Box::new(accepted.outcome)));
    }

    let attachment = controller.dispatch(&accepted.outcome.request)?;
    let run = &attachment.run;
    let mut source = None;
    let prepared = (|| -> Result<_, Error> {
        let process = BorrowedProcess::attach(instance)?;
        let first = process.snapshot()?;
        let target = project.register_target(
            run,
            "borrowed",
            serde_json::to_value(process.instance())?,
            false,
        )?;
        let mut definition = recording::resource_definition("resources", target.clone(), &first);
        definition.metadata["ownership"] = json!("borrowed");
        definition.metadata["code_profile"] = json!(CODE);
        let handle =
            source.insert(project.register_capture_source(run, definition, &attachment.request)?);
        handle.append(&[first.to_record("0", &target.id)?])?;
        handle.ready(json!({"first_acquisition":first.acquired,"scope":SCOPE}))?;
        Ok((process, target, first.acquired))
    })();
    let (process, target, first) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            fail(&controller, &attachment, source.as_ref(), &error)?;
            return Err(error);
        }
    };
    Ok(BeginObservation::Started(Box::new(Observation {
        controller,
        attachment,
        process,
        target,
        source: source.expect("registered before ready"),
        last: first.clone(),
        first,
        count: 1,
        ended: false,
    })))
}

fn fail(
    controller: &Controller,
    attachment: &RequestOutcome,
    source: Option<&SourceHandle>,
    error: &Error,
) -> Result<RequestOutcome, Error> {
    let reason = match error {
        Error::Platform(error) => json!(error),
        _ => json!({"message":error.to_string()}),
    };
    let mut result = json!({
        "error":reason, "complete":false, "collection_complete":false,
        "application_outcome":"unknown","cleanup_pending":false,
        "scope":SCOPE, "code_profile":CODE,
    });
    if let Some(source) = source {
        result["source"] = json!(source.id());
        if let Err(error) = source.close(result.clone()) {
            result["cleanup_pending"] = json!(true);
            result["cleanup_error"] = json!(error.to_string());
            controller.interrupted(&attachment.request)?;
        }
    }
    Ok(controller.complete(&attachment.request, attachment.generation, false, result)?)
}

impl Observation {
    /// The dispatch receipt. Use Controller::lookup_request for current status.
    pub fn attachment(&self) -> &RequestOutcome {
        &self.attachment
    }

    pub fn target(&self) -> &TargetRef {
        &self.target
    }

    pub fn source(&self) -> &SourceHandle {
        &self.source
    }

    /// Persist one more acquisition. A failed read ends the series at the last
    /// committed point. Never retry against a replacement process.
    pub fn snapshot(&mut self) -> Result<ResourceSnapshot, Error> {
        if self.ended {
            return Err(Error::Invalid("borrowed observation ended"));
        }
        let sample = (|| -> Result<_, Error> {
            let project = self.source.project();
            project.check_binding(&project.binding())?;
            let snapshot = self.process.snapshot()?;
            self.source
                .append(&[snapshot.to_record(&self.count.to_string(), &self.target.id)?])?;
            Ok(snapshot)
        })();
        match sample {
            Ok(snapshot) => {
                self.last = snapshot.acquired.clone();
                self.count += 1;
                Ok(snapshot)
            }
            Err(error) => {
                let gap = self.source.report_gap(
                    "failed-read",
                    json!({"error":error.to_string(),"attempt":self.count+1}),
                );
                self.abort(&error)?;
                gap?;
                Err(error)
            }
        }
    }

    /// Close at the last committed snapshot. No final read or wait for target exit.
    pub fn stop(&mut self, request_id: String) -> Result<RequestOutcome, Error> {
        self.detach(request_id, false)
    }

    /// End the observation as incomplete while retaining its committed prefix.
    pub fn cancel(&mut self, request_id: String) -> Result<RequestOutcome, Error> {
        self.detach(request_id, true)
    }

    fn detach(&mut self, request_id: String, cancel: bool) -> Result<RequestOutcome, Error> {
        let submission = self.controller.submit(RunRequest {
            project: self.source.project().binding(),
            request_id: Some(request_id),
            intent: RunIntent::Detach {
                run: self.attachment.run.clone(),
                attachment: self.attachment.request.clone(),
                cancel,
            },
        })?;
        let Submission::Accepted(accepted) = submission else {
            unreachable!("request id supplied")
        };
        if !accepted.newly_accepted {
            return Ok(accepted.outcome);
        }
        let control = self.controller.dispatch(&accepted.outcome.request)?;
        self.process.stop();
        let mut report = json!({
            "ownership":"borrowed", "target":self.target, "source":self.source.id(),
            "scope":SCOPE, "code_profile":CODE, "series_count":self.count,
            "first_acquisition":self.first, "last_acquisition":self.last,
            "complete":!cancel, "collection_complete":!cancel, "cancelled":cancel,
            "application_outcome":"unknown", "cleanup_pending":false,
        });
        let closed = self.source.close(report.clone());
        if let Err(error) = &closed {
            report["complete"] = json!(false);
            report["collection_complete"] = json!(false);
            report["error"] = json!(error.to_string());
            report["cleanup_pending"] = json!(!self.source.status().is_ok_and(|s| s.closed));
        }
        // Detach advanced the generation. Confirm cleanup without making the
        // original attachment appear to have completed before the fence.
        self.controller.reconcile(
            &self.attachment.request,
            report.clone(),
            report["cleanup_pending"] == false,
        )?;
        self.ended = true;
        Ok(self.controller.complete(
            &control.request,
            control.generation,
            closed.is_ok(),
            report,
        )?)
    }

    /// End a foreground owner session without a stop acknowledgment.
    pub fn disconnect(mut self) -> Result<RequestOutcome, Error> {
        self.abort(&Error::Invalid("borrowed observation owner disconnected"))
    }

    fn abort(&mut self, error: &Error) -> Result<RequestOutcome, Error> {
        if self.ended {
            return Ok(self.controller.lookup(&self.attachment.request)?);
        }
        self.process.stop();
        let outcome = fail(
            &self.controller,
            &self.attachment,
            Some(&self.source),
            error,
        )?;
        self.ended = true;
        Ok(outcome)
    }
}

impl Drop for Observation {
    fn drop(&mut self) {
        if !self.ended {
            let _ = self.abort(&Error::Invalid("borrowed observation owner disconnected"));
        }
    }
}
