//! local command launches share the durable measurement journal. only a host
//! entry point can construct this request, never a remote measurement intent.
use super::super::{Result, Server, State, control, import, state::fingerprint, text};
use crate::{
    CapturePlan,
    capture::{Backend, prepare_capture},
    direct::NativeCommand,
    inputs::file_digest,
};
use hunin_core::{
    control::{
        Controller, Investigation, NewRun, RequestOutcome, RunIntent, RunRequest, Submission,
    },
    project::Project,
};
use hunin_runtimes::RuntimeKind;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub input: Option<String>,
    pub investigation: Option<String>,
    pub program: Program,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Program {
    Native(NativeCommand),
    Runtime {
        runtime: String,
        executable: PathBuf,
        workload: PathBuf,
        directory: PathBuf,
        arguments: Vec<String>,
        xdebug_extension: Option<PathBuf>,
        timeout_ms: u64,
    },
}

impl Record {
    // resolve and verify again inside the owner before allocating a run.
    fn identity(&self) -> Result<Value> {
        if self
            .input
            .as_ref()
            .is_some_and(|s| s.trim().is_empty() || s.len() > 256)
        {
            return Err("input label must contain 1..256 bytes".into());
        }
        let (exe, dir, timeout, mut files) = match &self.program {
            Program::Native(cmd) => {
                let files: Vec<(&str, &PathBuf)> = {
                    #[cfg(windows)]
                    {
                        cmd.pdb.iter().map(|f| ("pdb", f)).collect()
                    }
                    #[cfg(not(windows))]
                    {
                        Vec::new()
                    }
                };
                (&cmd.executable, &cmd.directory, cmd.timeout_ms, files)
            }
            Program::Runtime {
                runtime,
                executable,
                workload,
                directory,
                arguments,
                xdebug_extension,
                timeout_ms,
            } => {
                let kind: RuntimeKind = serde_json::from_value(json!(runtime))?;
                if !arguments.is_empty()
                    && !matches!(kind, RuntimeKind::CPython | RuntimeKind::PyPy)
                {
                    return Err("only python scripts accept additional runtime arguments".into());
                }
                if (kind == RuntimeKind::PHP) != xdebug_extension.is_some() {
                    return Err(
                        "php requires an xdebug extension, other runtimes cannot use one".into(),
                    );
                }
                let mut files = vec![("workload", workload)];
                files.extend(xdebug_extension.iter().map(|p| ("xdebug", p)));
                (executable, directory, *timeout_ms, files)
            }
        };
        if !dir.is_absolute() || !dir.is_dir() || timeout == 0 {
            return Err("expected an absolute working directory and positive timeout".into());
        }
        files.push(("executable", exe));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if exe.metadata()?.permissions().mode() & 0o111 == 0 {
                return Err(format!("cannot execute {}", exe.display()).into());
            }
        }
        let mut identity = json!({});
        for (key, path) in files {
            if !path.is_absolute() || !path.is_file() {
                return Err(format!("invalid {key} file: {}", path.display()).into());
            }
            identity[key] = json!(file_digest(path)?);
        }
        Ok(identity)
    }

    pub(super) fn from_intent(i: &Value) -> Result<Self> {
        Ok(serde_json::from_value(i["record"].clone())?)
    }

    pub(super) fn run(self, project: &Project, state: &State, a: &Value) -> Result<RequestOutcome> {
        let intent = &a["intent"];
        let producer = intent["kind"] == "producer";
        let files = self.identity()?;
        if !producer && files != intent["files"] {
            return Err("stale_binding: recording inputs changed".into());
        }
        let mut arguments = match &self.program {
            Program::Native(cmd) => json!({"native_command":1,"language":cmd.language}),
            Program::Runtime { runtime, .. } if producer => {
                let kind: RuntimeKind = serde_json::from_value(json!(runtime))?;
                json!({"runtime":format!("{kind:?}"),"http":intent["http"]})
            }
            Program::Runtime { runtime, .. } => json!({"runtime":runtime}),
        };
        arguments["plan_sha256"] = json!(fingerprint(&a["intent"]));
        let mut conditions = json!({});
        if let Some(label) = &self.input {
            conditions["input"] = json!(label);
            arguments["input"] = json!(label);
        }
        let investigation = match self.investigation {
            Some(id) => Investigation::Existing(project.reference(&id)),
            None => Investigation::New {
                name: "record".into(),
                metadata: json!({}),
            },
        };
        let controller = Controller::new(project.clone());
        let Submission::Accepted(accepted) = controller.submit(RunRequest {
            project: project.binding(),
            request_id: Some(text(a, "request_id")?.to_owned()),
            intent: RunIntent::Capture {
                run: NewRun {
                    investigation,
                    label: self.input,
                    conditions,
                },
                arguments,
            },
        })?
        else {
            unreachable!("record supplies a key")
        };
        if !accepted.newly_accepted {
            return Ok(accepted.outcome);
        }
        let peer = state.peer()?;
        let job = controller.dispatch(&accepted.outcome.request)?;
        let job = &job;
        control::drive_job(project, state, job, "running", move |stop| {
            match self.program {
                Program::Native(command) => {
                    let mut published = Ok(());
                    command.execute(project, &controller, job, Some(stop), |exit| {
                        if producer {
                            published = peer.record(
                                &job.request.id,
                                &json!({
                                    "status":"pending","phase":"finalizing","data":exit,
                                    "receipt":{"request_id":job.request.id,"run":job.run.id}
                                }),
                            );
                        }
                    })?;
                    published?;
                }
                Program::Runtime {
                    runtime,
                    executable,
                    workload,
                    directory,
                    arguments,
                    xdebug_extension,
                    timeout_ms,
                } => {
                    let plan = CapturePlan {
                        request: job.request.clone(),
                        run: job.run.clone(),
                        runtime: serde_json::from_value(json!(runtime))?,
                        executable,
                        workload,
                        xdebug_extension,
                        conditions: json!({}),
                        environment: if intent["http"] == true {
                            [("HUNIN_HTTP_REQUESTS".into(), "1".into())].into()
                        } else {
                            Default::default()
                        },
                        read_paths: vec![],
                        write_paths: vec![],
                    };
                    let script = (!producer
                        && matches!(plan.runtime, RuntimeKind::CPython | RuntimeKind::PyPy))
                    .then_some((directory.as_path(), arguments.as_slice()));
                    let mut files = vec![
                        ("executable", plan.executable.clone()),
                        ("workload", plan.workload.clone()),
                    ];
                    files.extend(plan.xdebug_extension.iter().cloned().map(|p| ("xdebug", p)));
                    let mut capture = prepare_capture(
                        project.clone(),
                        &controller,
                        job,
                        Some(stop),
                        files,
                        |area| Backend::runtime(&plan, area, script, None),
                    )?;
                    capture.release()?;
                    let report = capture.finish_for(
                        Duration::from_millis(timeout_ms),
                        intent["function"].as_str(),
                    )?;
                    if let Some(expected) = intent.get("expected") {
                        use hunin_core::compare::CheckOutcome;
                        let check = if report.application_success
                            && report.application.get("output") == Some(expected)
                        {
                            CheckOutcome::Passed
                        } else {
                            CheckOutcome::Failed
                        };
                        project.record_output_check(
                            &job.run,
                            "expected",
                            &format!("exact json output sha256 {}", fingerprint(expected)),
                            check,
                        )?;
                    }
                }
            }
            Ok(())
        })
    }
}

impl Server {
    pub fn import_parser(&self) -> Value {
        import::parser()
    }

    pub fn plan_record(&self, request: Record) -> Result<Value> {
        let files = request.identity()?;
        let metrics = match &request.program {
            Program::Native(_) => json!(["capture_elapsed"]),
            Program::Runtime { .. } => json!(["capture_elapsed", "process_cpu"]),
        };
        Ok(
            json!({"status":"complete","data":{"files":files,"metrics":metrics,"effects":{"runs":1,"writes":"project evidence","workload":"one command with local user permissions"}}}),
        )
    }

    pub fn record(&self, project: Value, key: String, request: Record) -> Result<Value> {
        if !hunin_core::control::is_sidecar_request_id(&key) {
            return Err("request_id must be 32 lowercase hexadecimal characters".into());
        }
        let config = &self.config;
        let binding = config.select(&json!({"project":project}))?;
        if Project::discover_binding(&config.data_root, binding.project_id())? != binding {
            return Err("stale_binding".into());
        }
        let files = request.identity()?;
        let a = json!({"project":binding,"request_id":key,"intent":{"kind":"record","record":request,"files":files}});
        let mut reply = self.write(config, &binding, "measure", &a)?;
        reply["project"] = project;
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_rejects_a_replaced_script_before_allocating_a_run() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("work.py");
        std::fs::write(&script, "print(4)").unwrap();
        let project = Project::create(dir.path(), "test").unwrap();
        let state = State::writer(dir.path(), Some(&project.binding())).unwrap();
        let before = project.revision().unwrap();
        let record = Record {
            input: None,
            investigation: None,
            program: Program::Runtime {
                runtime: "python".into(),
                executable: std::env::current_exe().unwrap(),
                workload: script.clone(),
                directory: dir.path().to_owned(),
                arguments: vec![],
                xdebug_extension: None,
                timeout_ms: 100,
            },
        };
        let intent = json!({"record":record,"files":record.identity().unwrap()});
        std::fs::write(script, "print(5)").unwrap();
        let error = record
            .run(
                &project,
                &state,
                &json!({"intent":intent,"request_id":Project::new_id().unwrap()}),
            )
            .err()
            .unwrap();
        assert!(error.to_string().contains("stale_binding"));
        assert_eq!(before, project.revision().unwrap());
    }
}
