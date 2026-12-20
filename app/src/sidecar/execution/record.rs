//! local command launches share the durable measurement journal. only a host
//! entry point can construct this request, never a remote measurement intent.
use super::super::{Result, Server, State, control, import, state::fingerprint, text};
use crate::{CaptureTarget, RuntimeCapturePlan, direct::NativeCommand, inputs::file_digest};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<hunin_runtimes::context::Context>,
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
    fn identity(&mut self, replay: Option<&Value>) -> Result<Value> {
        let mut identity = json!({});
        if let Some(cx) = self.context.as_mut() {
            cx.resolve_paths()?;
            if cx.compiler.is_some() || !cx.build.is_empty() || !cx.build_args.is_empty() {
                return Err(
                    "record takes an existing program; select a compiled SDK workspace to build"
                        .into(),
                );
            }
            let needs_loader = !cx.sources.is_empty()
                || !cx.modules.is_empty()
                || !cx.libraries.is_empty()
                || cx.bootstrap.is_some()
                || cx.config.is_some();
            let interpreter = match &mut self.program {
                Program::Native(cmd) => {
                    if needs_loader || cx.executable.is_some() || cx.xdebug_extension.is_some() {
                        return Err(
                            "supply the native command after -- and omit loader settings".into(),
                        );
                    }
                    cmd.directory = cx.cwd().to_owned();
                    &mut cmd.executable
                }
                Program::Runtime {
                    runtime,
                    executable,
                    directory,
                    xdebug_extension,
                    ..
                } => {
                    let kind: RuntimeKind = serde_json::from_value(json!(runtime))?;
                    *directory = cx.cwd().to_owned();
                    if let Some(extension) = &cx.xdebug_extension {
                        if xdebug_extension.as_ref().is_some_and(|p| p != extension) {
                            return Err("conflicting xdebug extension".into());
                        }
                        *xdebug_extension = Some(extension.clone());
                    }
                    let name = match kind {
                        RuntimeKind::CPython => "python",
                        RuntimeKind::PyPy => "pypy",
                        RuntimeKind::Node => "node",
                        RuntimeKind::Bun => "bun",
                        RuntimeKind::Deno => "deno",
                        RuntimeKind::CRuby => "ruby",
                        RuntimeKind::PHP => "php",
                        _ => "",
                    };
                    if matches!(name, "python" | "pypy")
                        && cx.executable.is_none()
                        && executable.is_relative()
                    {
                        let mut choices = super::binding::context::environments(&cx.root, name);
                        if choices.len() > 1 {
                            return Err(
                                "choose a Python interpreter with context.executable".into()
                            );
                        }
                        cx.executable = choices.pop();
                    }
                    if !name.is_empty() {
                        hunin_runtimes::context::loader::discover(cx, name)?;
                    } else if needs_loader {
                        return Err("use a compiled SDK workspace for build or link inputs".into());
                    }
                    executable
                }
            };
            if let Some(exe) = &cx.executable {
                if interpreter.is_absolute() && interpreter != exe {
                    return Err("executable conflicts with the context".into());
                }
                *interpreter = exe.clone();
            }
            cx.environment()?;
            identity["context_sha256"] = json!(crate::inputs::context_digest(cx)?);
        }
        let program = match &mut self.program {
            Program::Native(cmd) => &mut cmd.executable,
            Program::Runtime { executable, .. } => executable,
        };
        if program.is_relative() && program.components().count() == 1 {
            // pin both search order and bytes. the owner independently
            // resolves the same bare name before allocating a run.
            let resolved = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .filter(|dir| dir.is_absolute())
                .map(|dir| {
                    let path = dir.join(&*program);
                    #[cfg(windows)]
                    if path.extension().is_none() {
                        return path.with_extension("exe");
                    }
                    path
                })
                .find(|path| path.is_file());
            if let Some(path) = resolved {
                identity["resolved"] = json!(fingerprint(&json!(path)));
                *program = path;
            } else if let Some(files) = replay {
                identity["resolved"] = files["resolved"].clone();
                identity["executable"] = files["executable"].clone();
            } else {
                return Err(format!("executable not found on PATH: {}", program.display()).into());
            }
        }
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
        if !dir.is_absolute() || (replay.is_none() && !dir.is_dir()) || timeout == 0 {
            return Err("expected an absolute working directory and positive timeout".into());
        }
        if identity.get("executable").is_none() {
            files.push(("executable", exe));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if replay.is_none() && exe.metadata()?.permissions().mode() & 0o111 == 0 {
                return Err(format!("cannot execute {}", exe.display()).into());
            }
        }
        for (key, path) in files {
            if let Some(frozen) = replay
                && !path.try_exists()?
            {
                identity[key] = frozen[key].clone();
                continue;
            }
            if !path.is_absolute() || !path.is_file() {
                return Err(format!("invalid {key} file: {}", path.display()).into());
            }
            identity[key] = json!(file_digest(path)?);
        }
        Ok(identity)
    }

    pub(super) fn producer_digest(&mut self) -> Result<String> {
        let files = self
            .identity(None)
            .map_err(|_| "stale_binding: cannot verify recording inputs")?;
        Ok(fingerprint(&json!([self.program, files])))
    }

    pub(super) fn from_intent(i: &Value) -> Result<Self> {
        Ok(serde_json::from_value(i["record"].clone())?)
    }

    pub(super) fn run(
        mut self,
        project: &Project,
        state: &State,
        a: &Value,
    ) -> Result<RequestOutcome> {
        let intent = &a["intent"];
        let producer = intent["kind"] == "producer";
        if producer {
            if self.producer_digest()? != intent["digest"] {
                return Err("stale_binding: recording inputs changed".into());
            }
        } else if self.identity(None)? != intent["files"] {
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
        if let Some(cx) = &self.context {
            arguments["context_sha256"] = json!(crate::inputs::context_digest(cx)?);
        }
        // pin the requirement at admission. a completed application report is
        // sufficient to recompute its verdict, even after the owner exits.
        if let Some(expected) = intent.get("expected") {
            arguments["intent"] = json!({"checks":[{
                "mode":"output_equals",
                "scope":format!("exact json output sha256 {}", fingerprint(expected)),
                "expected":expected
            }]});
        }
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
        let job = controller.dispatch(&accepted.outcome.request)?;
        let job = &job;
        let peer = state.peer()?;
        let stage = if matches!(self.program, Program::Runtime { .. }) {
            "preparing"
        } else {
            "running"
        };
        control::drive_job(project, state, job, stage, move |stop| {
            match self.program {
                Program::Native(command) => {
                    command.execute_in(
                        project,
                        &controller,
                        job,
                        Some(stop),
                        self.context.as_ref(),
                        |_| {},
                    )?;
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
                    let runtime = serde_json::from_value(json!(runtime))?;
                    let plan = RuntimeCapturePlan {
                        runtime,
                        python_script: (!producer
                            && matches!(runtime, RuntimeKind::CPython | RuntimeKind::PyPy))
                        .then_some((directory, arguments)),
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
                    let mut capture = CaptureTarget::Runtime(plan).prepare_in(
                        project,
                        &controller,
                        job,
                        Some(stop),
                        self.context.as_ref(),
                    )?;
                    capture.release()?;
                    let released = std::time::Instant::now();
                    control::phase(project, &peer, job, "running", &["cancel"])?;
                    capture.finish_for(
                        Duration::from_millis(timeout_ms).saturating_sub(released.elapsed()),
                        intent["function"].as_str(),
                    )?;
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

    pub fn plan_record(&self, mut request: Record) -> Result<Value> {
        let files = request.identity(None)?;
        let metrics = match &request.program {
            Program::Native(_) => json!(["capture_elapsed"]),
            Program::Runtime { .. } => json!(["capture_elapsed", "process_cpu"]),
        };
        Ok(
            json!({"status":"complete","data":{"files":files,"metrics":metrics,"effects":{"runs":1,"writes":"project evidence","workload":"one command with local user permissions"}}}),
        )
    }

    pub fn record(&self, project: Value, key: String, mut request: Record) -> Result<Value> {
        if !hunin_core::control::is_sidecar_request_id(&key) {
            return Err("request_id must be 32 lowercase hexadecimal characters".into());
        }
        let config = &self.config;
        let binding = config.select(&json!({"project":project}))?;
        if Project::discover_binding(&config.data_root, binding.project_id())? != binding {
            return Err("stale_binding".into());
        }
        let mut a =
            json!({"project":binding,"request_id":key,"intent":{"kind":"record","record":request}});
        let mut reply = if let Some(state) = State::reader(&config.data_root, Some(&binding))?
            && let Some(prior) = state.replay_input("measure", &mut a)?
        {
            let files = &a["intent"]["files"];
            // the journal already checked the complete submitted context. recover
            // that request even when the checkout was edited or removed.
            if request.context.is_none() && &request.identity(Some(files))? != files {
                return Err("conflict: recording inputs changed".into());
            }
            self.resolve(&state, &binding, &key, prior)?
        } else {
            a["intent"]["files"] = request.identity(None)?;
            self.write(config, &binding, "measure", &a)?
        };
        reply["project"] = project;
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_does_not_redirect_a_native_command_or_drop_imports() {
        let dir = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut record: Record = serde_json::from_value(json!({
            "context":{"root":dir.path(),"executable":exe},
            "program":{"native":{"language":"rust","executable":"worker","directory":dir.path(),"arguments":[],"timeout_ms":100}}
        })).unwrap();
        assert!(
            record
                .identity(None)
                .unwrap_err()
                .to_string()
                .contains("native command")
        );
        let cx = record.context.as_mut().unwrap();
        cx.executable = None;
        cx.sources.push(dir.path().into());
        assert!(
            record
                .identity(None)
                .unwrap_err()
                .to_string()
                .contains("loader settings")
        );
    }

    #[test]
    fn owner_rejects_a_replaced_script_before_allocating_a_run() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("work.py");
        std::fs::write(&script, "print(4)").unwrap();
        let project = Project::create(dir.path(), "test").unwrap();
        let state = State::writer(dir.path(), Some(&project.binding())).unwrap();
        let before = project.revision().unwrap();
        let mut record = Record {
            context: None,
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
        let files = record.identity(None).unwrap();
        let intent = json!({"record":record,"files":files});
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
