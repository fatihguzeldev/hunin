//! a host-defined native command runs once, even when its profile cannot be imported.
use crate::{
    Error,
    capture::{check_cancelled, cleanup_area, publish_spool},
    measurements::finish_launch,
};
use hunin_core::{
    control::{
        Controller, Investigation, NewRun, RequestOutcome, RunIntent, RunRequest, Submission,
    },
    project::{Project, ProjectBinding, TargetRef},
    records::SourceHandle,
};
use hunin_platforms::native::{Language, direct};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeCommand {
    pub language: Language,
    pub executable: PathBuf,
    #[serde(default)]
    pub arguments: Vec<String>,
    pub directory: PathBuf,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[cfg(windows)]
    pub pdb: Option<PathBuf>,
}

fn default_timeout_ms() -> u64 {
    60_000
}

#[derive(Default, Serialize)]
struct Report {
    application_success: Option<bool>,
    exit_code: Option<i32>,
    signal: Option<i32>,
    timed_out: Option<bool>,
    elapsed_ns: Option<String>,
    collection_complete: bool,
    target: Option<TargetRef>,
    source: Option<String>,
    warnings: Vec<String>,
    cleanup_pending: bool,
    temporary_area: Option<PathBuf>,
}

impl NativeCommand {
    /// only the input label is caller-supplied. never interpret it as an argument.
    pub fn measure(
        &self,
        project: &Project,
        binding: ProjectBinding,
        request_id: String,
        input: String,
    ) -> Result<RequestOutcome, Error> {
        self.measure_with_exit(project, binding, request_id, input, |_| {})
    }

    /// notify a connected client of application exit before finalization. replays
    /// return the stored outcome and never emit a second application exit.
    pub fn measure_with_exit(
        &self,
        project: &Project,
        binding: ProjectBinding,
        request_id: String,
        input: String,
        on_exit: impl FnOnce(serde_json::Value),
    ) -> Result<RequestOutcome, Error> {
        let controller = Controller::new(project.clone());
        let accepted = self.submit(&controller, binding, request_id, input)?;
        if !accepted.newly_accepted {
            return Ok(accepted.outcome);
        }
        let dispatched = controller.dispatch(&accepted.outcome.request)?;
        self.execute(project, &controller, &dispatched, None, on_exit)
    }

    pub(crate) fn submit(
        &self,
        controller: &Controller,
        binding: ProjectBinding,
        request_id: String,
        input: String,
    ) -> Result<hunin_core::control::AcceptedRequest, Error> {
        if !self.executable.is_absolute()
            || !self.directory.is_absolute()
            || self.timeout_ms == 0
            || input.trim().is_empty()
            || input.len() > 256
        {
            return Err(Error::Invalid(
                "expected absolute native paths, positive timeout and a 1..256 byte input identity",
            ));
        }
        #[cfg(windows)]
        if self.pdb.as_ref().is_some_and(|p| !p.is_absolute()) {
            return Err(Error::Invalid("expected absolute PDB path"));
        }

        // bind retries to the entire host plan without publishing its arguments.
        let digest = Sha256::digest(serde_json::to_vec(self)?);
        let submission = controller.submit(RunRequest {
            project: binding,
            request_id: Some(request_id),
            intent: RunIntent::Capture {
                run: NewRun {
                    investigation: Investigation::New {
                        name: "native command".into(),
                        metadata: json!({}),
                    },
                    label: Some(input.clone()),
                    conditions: json!({"input":input,"language":self.language}),
                },
                arguments: json!({
                    "native_command":1,
                    "language":self.language,
                    "input":input,
                    "plan_sha256":format!("{digest:x}"),
                    "scope":"one native command, main process only"
                }),
            },
        })?;
        let Submission::Accepted(accepted) = submission else {
            unreachable!("request id supplied")
        };
        Ok(accepted)
    }

    pub(crate) fn execute(
        &self,
        project: &Project,
        controller: &Controller,
        dispatched: &RequestOutcome,
        stop: Option<Arc<AtomicBool>>,
        on_exit: impl FnOnce(serde_json::Value),
    ) -> Result<RequestOutcome, Error> {
        let key = &dispatched.request;
        let mut area = None;
        let mut source = None;
        let mut report = Report::default();
        let capture = (|| -> Result<(), Error> {
            check_cancelled(&stop)?;
            let _grant = crate::capacity::Grant::acquire()?;
            let tmp = tempfile::Builder::new()
                .prefix("capture-")
                .tempdir_in(project.directory().join("tmp"))?;
            crate::capacity::check_space(tmp.path())?;
            controller.bind_capture_directory(key, tmp.path())?;
            let path = area.insert(tmp).path();
            let mut command = Command::new(&self.executable);
            if dispatched.arguments.get("measurement").is_some() {
                command.env_clear();
            }
            command
                .args(&self.arguments)
                .current_dir(&self.directory)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            let pdb = self.pdb.as_deref();
            #[cfg(not(windows))]
            let pdb = None;
            let outcome = direct::run_controlled(
                &mut command,
                self.language,
                Duration::from_millis(self.timeout_ms),
                path,
                pdb,
                stop.as_deref(),
                |status, timed_out, elapsed| {
                    // capture the wait result before any fallible profile or storage work.
                    report.application_success = Some(status.success() && !timed_out);
                    report.timed_out = Some(timed_out);
                    report.exit_code = status.code();
                    #[cfg(unix)]
                    {
                        use std::os::unix::process::ExitStatusExt;
                        report.signal = status.signal();
                    }
                    report.elapsed_ns = Some(elapsed.as_nanos().to_string());
                    on_exit(
                        json!({"request_id":key.id,"run":dispatched.run.id,"state":dispatched.state,
                        "profile_pending":true,"application_success":report.application_success,
                        "exit_code":report.exit_code,"signal":report.signal,"timed_out":report.timed_out,
                        "elapsed_ns":report.elapsed_ns}),
                    );
                },
            )?;
            report.import(project, dispatched, outcome, &mut source, &stop, path)
        })();

        let published = capture.is_ok();
        if let Err(error) = capture {
            report.cleanup_pending = matches!(&error, Error::Platform(e) if e.kind == hunin_platforms::process::ErrorKind::CleanupPending);
            report.warnings.push(error.to_string());
        }
        if let Some(source) = source.as_ref()
            && let Err(error) = source.close(json!({
                "profile_import_complete":published,
                "supported_retention_complete":report.collection_complete,
                "application_success":report.application_success,
                "timed_out":report.timed_out
            }))
        {
            report.cleanup_pending = true;
            report.warnings.push(error.to_string());
        }
        if published
            && !report.cleanup_pending
            && let Some(source) = source
            && let Some(seal) = source.sealed_input(project.revision()?)?
            && let Err(error) = seal.remove(project)
        {
            report.cleanup_pending = true;
            report.warnings.push(error.to_string());
        }
        if let Err(error) = cleanup_area(
            &mut area,
            &mut report.temporary_area,
            report.cleanup_pending,
        ) {
            report.cleanup_pending = true;
            report.warnings.push(error.to_string());
        }
        if report.cleanup_pending {
            report.collection_complete = false;
        }
        // raw profile records keep the full issues. bound the control reply so
        // repeated warnings cannot prevent persisting the actual exit status.
        if report.warnings.len() > 32 {
            let omitted = report.warnings.len() - 32;
            report.warnings.truncate(32);
            report.warnings.push(format!("{omitted} more warnings"));
        }
        for warning in &mut report.warnings {
            warning.truncate(warning.floor_char_boundary(2048));
        }
        finish_launch(
            controller,
            dispatched,
            report.application_success == Some(true) && report.collection_complete,
            serde_json::to_value(report)?,
        )
    }
}

impl Report {
    fn import(
        &mut self,
        project: &Project,
        dispatched: &RequestOutcome,
        outcome: direct::Outcome<hunin_platforms::native::Recording>,
        source: &mut Option<SourceHandle>,
        stop: &Option<Arc<AtomicBool>>,
        area: &std::path::Path,
    ) -> Result<(), Error> {
        let run = &dispatched.run;
        let key = &dispatched.request;
        let mut recording = outcome.profile?;
        check_cancelled(stop)?;
        let instance = outcome.instance.ok_or(Error::Invalid(
            "native profile has no verified process identity",
        ))?;
        let target = project.register_target(
            run,
            &format!("target-{}", key.id),
            serde_json::to_value(&instance)?,
            true,
        )?;
        let definition = recording
            .profile
            .definition(&format!("code-{}", key.id), target.clone());
        let handle = source.insert(project.register_capture_source(run, definition, key)?);
        self.target = Some(target.clone());
        self.source = Some(handle.id().to_owned());
        handle.ready(
            json!({"basis":"post-exit import of native samples","scope":"main process only"}),
        )?;
        let (mut records, observed) =
            recording.stage(area, &target.id, instance.pid, stop.as_deref())?;
        check_cancelled(stop)?;
        publish_spool(handle, &mut records, &[], "native", stop.as_deref())?;
        self.warnings = recording.profile.issues;
        if !observed {
            self.warnings
                .push("no native samples for the selected process".into());
        }
        self.collection_complete = !outcome.timed_out && self.warnings.is_empty();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_executable_leaves_a_durable_failed_request() {
        let tmp = tempfile::tempdir().unwrap();
        let project = Project::create(tmp.path(), "failed-launch").unwrap();
        let mut plan: NativeCommand = serde_json::from_value(json!({
            "language":"c","executable":tmp.path().join("missing"), "directory":tmp.path()
        }))
        .unwrap();
        let id = Project::new_id().unwrap();
        let measure = |plan: &NativeCommand| {
            plan.measure(&project, project.binding(), id.clone(), "trial".into())
        };
        let first = measure(&plan).unwrap();
        let result = first.result.as_ref().unwrap();
        assert_eq!(first.state, "failed");
        assert!(result["application_success"].is_null());
        assert!(result["exit_code"].is_null());
        assert_eq!(result["collection_complete"], false);
        assert!(!result["warnings"].as_array().unwrap().is_empty());
        // a fresh launch would now hit a different filesystem error.
        std::fs::create_dir(&plan.executable).unwrap();
        let replay = measure(&plan).unwrap();
        assert_eq!(first.run, replay.run);
        assert_eq!(first.result, replay.result);
        assert_eq!(
            std::fs::read_dir(project.directory().join("tmp"))
                .unwrap()
                .count(),
            0
        );

        plan.arguments.push("different".into());
        assert!(matches!(
            measure(&plan),
            Err(Error::Core(hunin_core::project::Error::Conflict(_)))
        ));
    }
}
