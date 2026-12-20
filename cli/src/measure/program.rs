use super::{Context, Output, Result};
use hunin_app::{
    direct::NativeCommand,
    sidecar::{Program, Record},
};
use serde_json::json;
use std::{
    env,
    path::{Path, PathBuf},
};

#[derive(clap::Args)]
pub(crate) struct Command {
    /// native executable (c, cpp, rust, go) or runtime (python, node, ruby, etc.)
    #[arg(long, conflicts_with = "runtime")]
    language: Option<String>,
    /// select a prepared runtime workload, including go source
    #[arg(long)]
    runtime: Option<String>,
    /// workload label. program arguments go after --
    #[arg(long)]
    input: Option<String>,
    /// execution context as a json object, or - for stdin
    #[arg(long, value_name = "FILE", requires = "command")]
    context: Option<PathBuf>,
    /// path to the php xdebug extension
    #[arg(long)]
    xdebug_extension: Option<PathBuf>,
    /// windows native debug symbols
    #[cfg(windows)]
    #[arg(long)]
    pdb: Option<PathBuf>,
    /// maximum workload duration (ms, s, m)
    #[arg(long,value_parser=super::millis)]
    timeout: Option<u64>,
    /// executable followed by arguments, or runtime followed by its workload
    #[arg(last = true, value_name="COMMAND", num_args=1..)]
    command: Vec<String>,
}

fn executable(name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    if path.components().count() == 1 && path.is_relative() {
        // keep a bare command as submitted until the journal has been checked.
        return Ok(path.to_owned());
    }
    let program = env::current_dir()?.join(path);
    #[cfg(windows)]
    if program.extension().is_none() {
        return Ok(program.with_extension("exe"));
    }
    Ok(program)
}

impl Command {
    pub(super) fn supplied(&self) -> bool {
        self.language.is_some()
            || !self.command.is_empty()
            || self.timeout.is_some()
            || self.xdebug_extension.is_some()
            || {
                #[cfg(windows)]
                {
                    self.pdb.is_some()
                }
                #[cfg(not(windows))]
                {
                    false
                }
            }
    }
    pub(super) fn add_to_plan(self, proposal: &mut serde_json::Value) -> Result<()> {
        if let Some(runtime) = self.runtime {
            proposal["runtime"] = json!(runtime);
        }
        if let Some(input) = self.input {
            if !proposal["details"].is_null() && !proposal["details"].is_object() {
                return Err("expected proposal details object".into());
            }
            proposal["details"]["input"] = json!(input)
        }
        Ok(())
    }
    fn resolve(self, investigation: Option<String>) -> Result<Record> {
        let Some((name, args)) = self.command.split_first() else {
            return Err("supply the program after --".into());
        };
        let executable = executable(name)?;
        let directory = env::current_dir()?;
        let timeout_ms = self.timeout.unwrap_or(60_000);
        let native = self
            .language
            .as_deref()
            .filter(|v| matches!(*v, "c" | "cpp" | "rust" | "go"));
        let program = if let Some(native) = native {
            if self.xdebug_extension.is_some() {
                return Err("xdebug is only used by php".into());
            }
            Program::Native(NativeCommand {
                language: serde_json::from_value(json!(native))?,
                executable,
                directory,
                arguments: args.to_vec(),
                timeout_ms,
                #[cfg(windows)]
                pdb: self.pdb.map(std::path::absolute).transpose()?,
            })
        } else {
            #[cfg(windows)]
            if self.pdb.is_some() {
                return Err("--pdb requires a native executable".into());
            }
            let runtime=self.runtime.or(self.language).ok_or(
                "choose --language for a native program or --runtime for a script or prepared workload",
            )?;
            let (workload, arguments) = args
                .split_first()
                .ok_or("expected an executable followed by a workload file")?;
            Program::Runtime {
                runtime,
                executable,
                directory,
                workload: std::path::absolute(workload)?,
                arguments: arguments.to_vec(),
                timeout_ms,
                xdebug_extension: self.xdebug_extension.map(std::path::absolute).transpose()?,
            }
        };
        let context = match self.context.as_deref() {
            Some(file) => Some(serde_json::from_value(crate::context::execution_context(
                Some(file),
                None,
            )?)?),
            None => None,
        };
        Ok(Record {
            context,
            program,
            input: self.input,
            investigation,
        })
    }
    pub(super) fn preview(self, cx: &Context) -> Result<Output> {
        let request = self.resolve(None)?;
        let label = match &request.program {
            Program::Native(n) => format!("{} (native)", n.executable.display()),
            Program::Runtime {
                runtime, workload, ..
            } => format!("{} ({runtime})", workload.display()),
        };
        let reply = cx.server.plan_record(request)?;
        if reply["status"] == "incomplete" {
            return super::incomplete(reply);
        }
        let metrics = reply["data"]["metrics"]
            .as_array()
            .ok_or("missing metrics")?
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Ok(Output::new(
            reply,
            format!(
                "plan   {label}\ncollect   function profile, {metrics}\neffects   launch once and save project evidence as the local user\nno program started"
            ),
        ))
    }
    pub(super) fn run(
        self,
        cx: &Context,
        investigation: Option<String>,
        detach: bool,
    ) -> Result<Output> {
        let request = self.resolve(investigation)?;
        let project = cx.binding()?;
        let reply = cx.server.record(project, cx.key()?, request)?;
        if reply["status"] == "incomplete" {
            return super::incomplete(reply);
        }
        cx.finish(reply, detach)
    }
}
