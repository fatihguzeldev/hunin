//! translate a local command or a project measurement into one durable submission.
mod borrowed;
mod program;
pub(crate) use borrowed::summary as observed_summary;

use crate::{Context, Output, Result, input};
use program::Command;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fmt::Write, path::PathBuf};

#[derive(clap::Subcommand)]
pub(crate) enum Measure {
    /// preview collection and effects without starting work
    Plan(Preview),
    /// launch one native program or runtime workload under a profiler
    #[command(
        after_help = "examples:\n  hunin record --language rust -- ./renderer scene.obj\n  hunin record --runtime python -- python3 workload.py arg\n  hunin record --runtime node -- node prepared.mjs\n\nonly python and pypy run ordinary scripts. other runtimes need prepared workloads.\nchild stdio is isolated. for custom measurements, see hunin custom init --help."
    )]
    Record {
        #[command(flatten)]
        program: Command,
        #[command(flatten)]
        options: Options,
    },
    /// observe an existing process's cpu time and resident bytes, leaving it running
    Attach {
        pid: u32,
        /// total observation period, at most 60s
        #[arg(long,value_parser=millis,default_value="10s")]
        duration: u64,
        /// time between samples (10ms minimum, at most 1024 samples)
        #[arg(long,value_parser=millis,default_value="100ms")]
        interval: u64,
        #[command(flatten)]
        options: Options,
    },
    /// execute a bound project method or an explicit measurement intent
    #[command(name = "measure")]
    Execute {
        #[arg(required_unless_present = "intent", conflicts_with = "intent")]
        method: Option<String>,
        /// name of the registered case
        #[arg(long, requires = "method", required_unless_present = "intent")]
        case: Option<String>,
        /// select the local binding shown by plan when a case has multiple bindings
        #[arg(long, requires = "case")]
        binding_revision: Option<String>,
        /// full measurement intent in a json file, or - for stdin
        #[arg(long)]
        intent: Option<PathBuf>,
        /// independent trials in order, stopping at the first incomplete result
        #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u32).range(1..=64))]
        repeat: u32,
        #[command(flatten)]
        options: Options,
    },
    /// import a retained artifact atomically or publish a local record array in batches
    Import {
        /// artifact entry id
        #[arg(required_unless_present = "file", conflicts_with = "file")]
        artifact: Option<String>,
        /// local hunin.records/1 json array. retry with the same --request-id and file after interruption
        #[arg(long, conflicts_with = "detach")]
        file: Option<PathBuf>,
        /// json schema declarations by name
        #[arg(long, visible_alias = "schema")]
        schemas: PathBuf,
        #[command(flatten)]
        options: Options,
    },
}

#[derive(clap::Args)]
pub(crate) struct Options {
    /// print a receipt without waiting for completion
    #[arg(long)]
    detach: bool,
    /// add the run to an existing investigation
    #[arg(long)]
    investigation: Option<String>,
}

impl Options {
    fn investigation(&self, cx: &Context) -> Result<Option<String>> {
        self.investigation
            .as_ref()
            .map(|id| {
                let r = cx.reference("investigation", id)?;
                Ok(r["id"].as_str().ok_or("missing investigation")?.to_owned())
            })
            .transpose()
    }

    fn submit(&self, cx: &Context, mut intent: Value, repeat: u32) -> Result<Output> {
        if !intent.is_object() {
            return Err("expected a measurement intent object".into());
        }
        if let Some(id) = self.investigation(cx)? {
            if intent.get("investigation").is_some() {
                return Err("intent already has an investigation".into());
            }
            intent["investigation"] = json!(id);
        }
        let key = cx.key()?;
        if repeat > 1 {
            // retries of this parent must resolve the very same child reservations.
            let trials: Vec<_> = (0..repeat)
                .map(|index| {
                    let digest = Sha256::digest(format!("hunin:trial:{key}:{index}"));
                    let id = format!("{digest:x}");
                    json!({"request_id":&id[..32],"intent":intent})
                })
                .collect();
            intent = json!({"kind":"ordered","trials":trials,"limits":{"runs":repeat}});
        }
        let reply = cx.call("measure", json!({"request_id":key,"intent":intent}))?;
        cx.finish(reply, self.detach)
    }
}

#[derive(clap::Args)]
pub(crate) struct Preview {
    #[command(flatten)]
    program: Command,
    /// observation requirement (e.g. elapsed, profile or exact_count)
    #[arg(long)]
    need: Option<String>,
    /// project-specific quantity
    #[arg(long)]
    quantity: Option<String>,
    /// reusable project method
    #[arg(long)]
    method: Option<String>,
    #[arg(long, requires = "method")]
    case: Option<String>,
    /// select one local binding for this method and case
    #[arg(long, requires = "case")]
    binding_revision: Option<String>,
    /// inspect an existing process
    #[arg(long)]
    pid: Option<u32>,
    /// read a structured proposal from json, or - for stdin
    #[arg(long)]
    file: Option<PathBuf>,
    /// verify target and input identities, without launching the workload
    #[arg(long)]
    verify_inputs: bool,
}

impl Preview {
    fn run(self, cx: &Context) -> Result<Output> {
        let mut args = json!({});
        if let Some(id) = self.method {
            args["method"] = crate::manage::method_ref(cx, &id)?;
        }
        if let Some(pid) = self.pid {
            if self.need.is_none() && self.quantity.is_none() && self.file.is_none() {
                args["observations"] = observations();
            }
            args["target"] = json!({"mode":"observe","pid":pid});
        }
        if let Some(path) = self.file {
            args["proposal"] = input(&path)?;
        }
        for (k, v) in [
            ("quantity", self.quantity),
            ("case", self.case),
            ("binding_revision", self.binding_revision),
            ("need", self.need),
        ] {
            if let Some(value) = v {
                args[k] = json!(value)
            }
        }
        if self.program.supplied() {
            if args != json!({}) {
                return Err("choose a command preview or a structured proposal".into());
            }
            return self.program.preview(cx);
        }
        self.program.add_to_plan(&mut args)?;
        if args == json!({}) {
            return Err("supply a measurement need, method, proposal, target or program".into());
        }
        args["verify_inputs"] = json!(self.verify_inputs);
        let reply = cx.call("plan", args)?;
        let text = if cx.json {
            String::new()
        } else {
            describe(&reply)?
        };
        Ok(Output::new(reply, text))
    }
}

fn observations() -> Value {
    json!([
        {"key":"resident","need":"snapshot","requirements":{"unit":"bytes"}},
        {"key":"cpu","need":"delta","requirements":{"unit":"ns","kind":"counter"}}
    ])
}

pub(crate) fn describe(reply: &Value) -> Result<String> {
    let mut text = format!(
        "plan   {} · no program started",
        reply["status"].as_str().unwrap_or("unknown")
    );
    let data = &reply["data"];
    if let Some(items) = data["observations"].as_object() {
        for (key, observation) in items {
            writeln!(text, "\n{key}")?;
            let entries = observation["candidates"]
                .as_array()
                .ok_or("missing candidates")?;
            if entries.is_empty() {
                text.push_str("  no known producer\n")
            }
            for entry in entries {
                let name = entry["method"]
                    .as_str()
                    .or_else(|| entry["source"].as_str())
                    .unwrap_or("custom");
                let status = entry["match"].as_str().unwrap_or("unknown");
                write!(text, "  {status:<14} {name}")?;
                for field in ["mode", "need", "profile_basis", "unit", "reason", "limit"] {
                    if let Some(value) = entry[field].as_str() {
                        write!(text, " · {value}")?
                    }
                }
                text.push('\n');
            }
        }
    }
    if let Some(missing) = reply["missing"].as_array() {
        let fields = missing.iter().filter_map(Value::as_str).collect::<Vec<_>>();
        write!(text, "\nneeded   {}", fields.join(", "))?;
    }
    if let Some(choices) = data["choices"].as_object() {
        for (key, values) in choices {
            let flag = if key == "environment" {
                "executable".into()
            } else {
                key.replace('_', "-")
            };
            for value in values.as_array().into_iter().flatten() {
                write!(
                    text,
                    "\n  --{flag} {}",
                    crate::context::choice_label(reply, key, value)
                )?;
            }
        }
    }
    for reason in reply["reasons"].as_array().into_iter().flatten() {
        write!(text, "\n{}", crate::reads::label(reason))?;
    }
    if let Some(effects) = data["effects"].as_object() {
        write!(
            text,
            "\nplanned runs   {} · {}",
            effects["runs"],
            effects["cleanup"].as_str().unwrap_or("unknown cleanup")
        )?;
    }
    Ok(text)
}

fn millis(s: &str) -> std::result::Result<u64, String> {
    let (digits, scale) = if let Some(v) = s.strip_suffix("ms") {
        (v, 1)
    } else if let Some(v) = s.strip_suffix('s') {
        (v, 1000)
    } else if let Some(v) = s.strip_suffix('m') {
        (v, 60_000)
    } else {
        return Err("expected a duration such as 100ms, 10s or 1m".into());
    };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|v| v.checked_mul(scale))
        .filter(|v| *v > 0 && *v <= 86_400_000)
        .ok_or_else(|| "expected a positive duration up to 24h".into())
}

pub(crate) fn incomplete(reply: Value) -> Result<Output> {
    let text = describe(&reply)?;
    Ok(Output {
        value: reply,
        text,
        code: 1,
    })
}

fn planned(cx: &Context, mut args: Value, options: Options, repeat: u32) -> Result<Output> {
    args["verify_inputs"] = json!(true);
    let mut reply = cx.call("plan", args.clone())?;
    if args.get("binding_revision").is_none()
        && let Some(choice) = cx.choose("binding_revision", &reply)?
    {
        args["binding_revision"] = json!(choice);
        reply = cx.call("plan", args)?;
    }
    match reply.pointer("/next/arguments/intent") {
        Some(intent) => options.submit(cx, intent.clone(), repeat),
        None => incomplete(reply),
    }
}

impl Measure {
    pub(crate) fn run(self, cx: &Context) -> Result<Output> {
        match self {
            Self::Plan(args) => args.run(cx),
            Self::Record { program, options } => {
                program.run(cx, options.investigation(cx)?, options.detach)
            }
            Self::Attach {
                pid,
                duration,
                interval,
                options,
            } => {
                if duration > 60_000
                    || interval < 10
                    || !duration.is_multiple_of(interval)
                    || duration / interval >= 1024
                {
                    return Err("duration must be a multiple of interval (10ms minimum), at most 60s and 1024 samples including the initial sample".into());
                }
                let schedule = json!({"count":duration/interval+1,"interval_ms":interval});
                let spec = json!({"target":{"pid":pid,"mode":"observe"},"observations":observations(),"details":{"limits":schedule}});
                planned(cx, spec, options, 1)
            }
            Self::Execute {
                method,
                case,
                binding_revision,
                intent,
                repeat,
                options,
            } => {
                if let Some(path) = intent {
                    return options.submit(cx, input(&path)?, repeat);
                }
                let method = crate::manage::method_ref(cx, &method.ok_or("expected a method")?)?;
                let mut args = json!({"method":method,"case":case});
                if let Some(id) = binding_revision {
                    args["binding_revision"] = json!(id);
                }
                planned(cx, args, options, repeat)
            }
            Self::Import {
                artifact,
                file,
                schemas,
                options,
            } => {
                if let Some(path) = file {
                    let reply = cx.server.import_file(
                        cx.selection()?,
                        &cx.key()?,
                        &path,
                        &schemas,
                        options.investigation(cx)?,
                        input,
                    )?;
                    let summary = serde_json::to_string_pretty(&reply["receipt"])?;
                    return Ok(Output::new(reply, summary));
                }
                let reference = cx.reference("entry", &artifact.ok_or("expected an artifact")?)?;
                let intent = json!({"kind":"import","parser":cx.server.import_parser(),"artifact":reference,"schemas":input(&schemas)?});
                options.submit(cx, intent, 1)
            }
        }
    }
}
