//! terminal choices for the same local project measurements used over mcp.
use crate::{Context, Output, Result, context::execution_context, measure, reads::label, sdk};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{
    fmt::Write,
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub(crate) enum Custom {
    /// list named measurements available locally for this project
    List {
        #[arg(long)]
        cursor: Option<String>,
    },
    /// create an editable measurement for the selected project
    Init(Init),
    /// replace a measurement's execution context while keeping its script
    Configure {
        name: String,
        /// replacement json object or - for stdin (root defaults to current directory)
        #[arg(long, value_name = "FILE")]
        context: PathBuf,
        /// context revision from custom plan, required with --request-id
        #[arg(long)]
        revision: Option<String>,
    },
    /// check a named measurement without building or running it
    Plan { name: String },
    /// run the current measurement once with your account's permissions
    Run {
        name: String,
        /// require this exact plan digest from custom plan
        #[arg(long, value_name = "DIGEST")]
        plan_digest: Option<String>,
        /// input label (defaults to the measurement name)
        #[arg(long)]
        input: Option<String>,
        /// select a compatible profiler in addition to custom metrics
        #[arg(long)]
        collector: Option<String>,
        /// function for a collector that supports a function filter
        #[arg(long, requires = "collector")]
        function: Option<String>,
        /// print a receipt without waiting for completion
        #[arg(long)]
        detach: bool,
    },
}

#[derive(Args)]
#[command(after_help = r#"hunin custom init python resize --target worker
hunin custom run resize

an optional --context file can include project inputs
  {"root":".","target":"worker","sources":["src"],"inputs":["photo.png"],"env":["APP_MODE"]}

root is relative to the current directory. other paths are relative to the
selected target. supply variable names only. command options override the file."#)]
pub(crate) struct Init {
    #[command(flatten)]
    sdk: sdk::Target,
    /// local name for this measurement
    name: String,
    /// project root (defaults to the current directory)
    #[arg(long)]
    root: Option<PathBuf>,
    /// project subdirectory to measure, such as services/worker
    #[arg(long)]
    target: Option<PathBuf>,
    /// interpreter path, including any virtual environment
    #[arg(long)]
    executable: Option<PathBuf>,
    /// execution context as a json object, or - for stdin
    #[arg(long, value_name = "FILE")]
    context: Option<PathBuf>,
}

impl Init {
    fn run(self, cx: &Context) -> Result<Output> {
        let mut details = self.sdk.details();
        let mut context = execution_context(self.context.as_deref(), self.root)?;
        if let Some(path) = self.target {
            context["target"] = serde_json::to_value(path)?;
        }
        if let Some(path) = self.executable {
            context["executable"] = serde_json::to_value(path)?;
        }
        details["context"] = context;
        loop {
            let reply = cx.call("plan", json!({"details":details, "verify_inputs":true}))?;
            if reply["status"] == "complete" {
                details["runtime"] = reply["data"]["runtime"].clone();
                break;
            }
            let Some(field) = reply["missing"].get(0).and_then(Value::as_str) else {
                return measure::incomplete(reply);
            };
            let slot = match field {
                "environment" => &mut details["context"]["executable"],
                "target" => &mut details["context"]["target"],
                "runtime" | "browser" => &mut details[field],
                _ => return measure::incomplete(reply),
            };
            if !slot.is_null() {
                return measure::incomplete(reply);
            }
            let Some(choice) = cx.choose(field, &reply)? else {
                return measure::incomplete(reply);
            };
            *slot = json!(choice);
        }
        details["name"] = json!(self.name);
        let reply = sdk::stage(cx, details)?;
        if reply["status"] != "committed" || reply["data"]["available"] == false {
            return measure::incomplete(reply);
        }
        let data = &reply["data"];
        let script = Path::new(data["path"].as_str().ok_or("missing workspace path")?)
            .join(data["entry"].as_str().ok_or("missing probe entry")?);
        let text = format!(
            "project   {}\nedit      {}\nthen run  hunin custom run {}",
            label(&data["context"]["root"]),
            script.display(),
            self.name
        );
        Ok(Output::new(reply, text))
    }
}

impl Custom {
    pub(crate) fn run(self, cx: &Context) -> Result<Output> {
        match self {
            Self::List { cursor } => {
                let mut args = json!({"catalog":"custom"});
                if let Some(cursor) = cursor {
                    args["cursor"] = json!(cursor);
                }
                let reply = cx.call("find", args)?;
                let names = reply["data"]["custom"]
                    .as_array()
                    .ok_or("missing measurements")?;
                let mut text = names.iter().map(label).collect::<Vec<_>>().join("\n");
                if names.is_empty() {
                    text.push_str("no custom measurements · hunin custom init --help");
                }
                if let Some(cursor) = reply["cursor"].as_str() {
                    write!(text, "\nmore · hunin custom list --cursor {cursor}")?;
                }
                Ok(Output::new(reply, text))
            }
            Self::Init(args) => args.run(cx),
            Self::Configure {
                name,
                context,
                revision,
            } => {
                // retries must keep the revision that the first request expected.
                let revision = match revision {
                    Some(value) => json!(value),
                    None if cx.has_request_id() => {
                        return Err("use --revision from custom plan with --request-id".into());
                    }
                    None => {
                        let plan = cx.call("plan", json!({"details":{"custom":name}}))?;
                        plan["data"]
                            .get("revision")
                            .ok_or("missing context revision")?
                            .clone()
                    }
                };
                let context = execution_context(Some(&context), None)?;
                let reply = cx.call("configure", json!({
                    "action":"edit_context","details":{"name":name,"revision":revision,"context":context}
                }))?;
                if reply["status"] != "committed" {
                    return measure::incomplete(reply);
                }
                let text = format!(
                    "updated {name} · revision {}",
                    label(&reply["data"]["revision"])
                );
                Ok(Output::new(reply, text))
            }
            Self::Plan { name } => plan(cx, &name),
            Self::Run {
                name,
                plan_digest,
                input,
                collector,
                function,
                detach,
            } => {
                let mut intent =
                    json!({"kind":"custom","name":name,"input":input.as_ref().unwrap_or(&name)});
                for (key, value) in [
                    ("collector", collector),
                    ("function", function),
                    ("digest", plan_digest),
                ] {
                    if let Some(value) = value {
                        intent[key] = json!(value);
                    }
                }
                let reply = cx.call("measure", json!({"intent":intent}))?;
                if reply["status"] == "incomplete" {
                    return measure::incomplete(reply);
                }
                let mut out = cx.finish(reply, detach)?;
                if !detach && out.value["status"] == "terminal" && out.code == 0 {
                    measurements(cx, &mut out)?;
                }
                Ok(out)
            }
        }
    }
}

fn plan(cx: &Context, name: &str) -> Result<Output> {
    let reply = cx.call(
        "plan",
        json!({"details":{"custom":name},"verify_inputs":true}),
    )?;
    if reply["status"] != "complete" {
        let mut out = measure::incomplete(reply)?;
        if let Some(revision) = out.value["data"]["revision"].as_str() {
            write!(
                out.text,
                "\nupdate context · hunin custom configure {name} --context FILE --revision {revision}"
            )?;
        }
        return Ok(out);
    }
    let data = &reply["data"];
    let mut text = format!("{name} · no program started");
    for (field, value) in [
        ("runtime", &data["runtime"]),
        ("project", &data["context"]["root"]),
        ("executable", &data["context"]["executable"]),
        ("directory", &data["context"]["directory"]),
        ("workspace", &data["path"]),
        ("entry", &data["entry"]),
        ("revision", &data["revision"]),
        (
            "plan digest",
            &reply["next"]["arguments"]["intent"]["digest"],
        ),
    ] {
        if value.is_string() {
            write!(text, "\n{field:<14}{}", label(value))?;
        }
    }
    if data["effects"]["build"] == true {
        text.push_str("\nbuild before running");
    }
    if let Some(collectors) = data["collectors"].as_array() {
        let names = collectors
            .iter()
            .filter_map(|v| v["collector"].as_str())
            .collect::<Vec<_>>();
        write!(text, "\ncollectors    {}", names.join(", "))?;
    }
    Ok(Output::new(reply, text))
}

fn measurements(cx: &Context, out: &mut Output) -> Result<()> {
    let run = &out.value["receipt"]["run"];
    let page = match cx.call(
        "open",
        json!({"action":"measurements","lookup":{"run":run}}),
    ) {
        Ok(page) => page,
        Err(err) => {
            write!(out.text, "\nmeasurements unavailable · {err}")?;
            out.value["data"]["measurement_error"] = json!(err.to_string());
            return Ok(());
        }
    };
    let data = &page["data"];
    for event in data["events"].as_array().into_iter().flatten() {
        let m = &event["measurement"];
        write!(
            out.text,
            "\n{}  {} {}",
            label(&m["name"]),
            m["value"],
            label(&m["unit"])
        )?;
    }
    if !data["next"].is_null() {
        write!(
            out.text,
            "\nmore · hunin inspect {} --records --schema sdk.event",
            label(run)
        )?;
    }
    out.value["data"]["measurements"] = data.clone();
    Ok(())
}
