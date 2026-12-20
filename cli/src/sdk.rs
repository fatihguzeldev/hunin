//! local scaffolds and host-managed probe workspaces share the bundled sdk.
use crate::{Context, Output, Result};
use clap::{Args, Subcommand};
use hunin_runtimes::sdk;
use serde_json::{Value, json};
use std::{fmt::Write, path::PathBuf};

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub(crate) struct Sdk {
    #[command(subcommand)]
    command: Option<Command>,
    /// create a new editable probe for this language
    #[arg(required = true)]
    language: Option<String>,
    /// new directory for the probe
    #[arg(required = true)]
    directory: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// list the bundled languages
    List,
    /// show examples and reference material without launching a probe
    Guide {
        #[command(flatten)]
        target: Target,
        #[arg(long,default_value="quickstart",value_parser=["quickstart","api","records","build","execution","verify","limits","troubleshoot"])]
        topic: String,
    },
    /// prepare a private editable workspace for a project
    Stage(Target),
    /// delete a staged workspace after reviewing its current digest
    Release {
        workspace: String,
        #[arg(long)]
        digest: String,
    },
}

#[derive(Args)]
pub(crate) struct Target {
    language: String,
    #[arg(long)]
    runtime: Option<String>,
    #[arg(long,value_parser=["chromium","firefox"])]
    browser: Option<String>,
}

impl Target {
    pub(crate) fn details(&self) -> Value {
        let mut v = json!({"language":self.language});
        if let Some(runtime) = &self.runtime {
            v["runtime"] = json!(runtime);
        }
        if let Some(browser) = &self.browser {
            v["browser"] = json!(browser);
        }
        v
    }
}

pub(crate) fn stage(cx: &Context, mut details: Value) -> Result<Value> {
    let resolved = sdk::describe(
        details["language"].as_str().ok_or("expected a language")?,
        details["runtime"].as_str(),
        details["browser"].as_str(),
    )?;
    details["bundle"] = json!(resolved.bundle);
    cx.call("configure", json!({"action":"stage_sdk","details":details}))
}

impl Sdk {
    pub(crate) fn run(self, cx: &Context) -> Result<Output> {
        match self.command {
            None => {
                let language = self.language.ok_or("expected language")?;
                let dir = self
                    .directory
                    .ok_or("expected a directory for a new probe")?;
                let files = sdk::bundle(&language)?
                    .iter()
                    .map(|(name, _)| name)
                    .collect::<Vec<_>>();
                sdk::scaffold(&language, &dir)?;
                let text = format!("created {language} probe in {}", dir.display());
                Ok(Output::new(
                    json!({"status":"complete","data":{"language":language,"path":dir,"files":files}}),
                    text,
                ))
            }
            Some(Command::List) => {
                let langs = sdk::languages().collect::<Vec<_>>();
                Ok(Output::new(
                    json!({"status":"complete","data":{"languages":langs}}),
                    langs.join("\n"),
                ))
            }
            Some(Command::Guide { target, topic }) => {
                let mut args = target.details();
                args["topic"] = json!(topic);
                let v = cx.call("guide", args)?;
                let d = &v["data"];
                let mut text = format!(
                    "{} · {} · {}\n",
                    target.language,
                    topic,
                    d["entry"].as_str().unwrap_or("")
                );
                if topic == "execution" {
                    writeln!(text, "hunin custom init {} NAME", target.language)?;
                    writeln!(text, "hunin custom plan NAME")?;
                    writeln!(text, "hunin custom run NAME")?;
                    writeln!(
                        text,
                        "\nuse --context FILE at init for project inputs. see hunin custom init --help."
                    )?;
                    writeln!(text, "{}", d["imports"].as_str().unwrap_or(""))?;
                    if let Some(build) = d.pointer("/project/build") {
                        writeln!(
                            text,
                            "{} expected output is {}.",
                            build["instructions"].as_str().unwrap_or(""),
                            build["output"].as_str().unwrap_or("")
                        )?;
                    }
                }
                for field in [
                    "build",
                    "example",
                    "api",
                    "metrics",
                    "contract",
                    "records",
                    "verify",
                    "expected_output",
                    "checks",
                    "remedies",
                    "limits",
                ] {
                    if field == "build" && topic == "execution" {
                        continue;
                    }
                    if let Some(value) = d.get(field) {
                        writeln!(text, "\n{field}")?;
                        if let Some(s) = value.as_str() {
                            writeln!(text, "{s}")?;
                        } else {
                            writeln!(text, "{}", serde_json::to_string_pretty(value)?)?;
                        }
                    }
                }
                Ok(Output::new(v, text))
            }
            Some(Command::Stage(target)) => {
                let v = stage(cx, target.details())?;
                if v["status"] != "committed" {
                    return Ok(Output::from(v));
                }
                let data = &v["data"];
                let text = format!(
                    "workspace {}\npath      {}\nentry     {}\ndigest    {}",
                    data["workspace"].as_str().ok_or("missing workspace")?,
                    data["path"].as_str().ok_or("missing workspace path")?,
                    data["entry"].as_str().ok_or("missing probe entry")?,
                    data["digest"].as_str().ok_or("missing workspace digest")?
                );
                Ok(Output::new(v, text))
            }
            Some(Command::Release { workspace, digest }) => {
                let v=cx.call("configure",json!({"action":"release_sdk","details":{"workspace":workspace,"digest":digest}}))?;
                if v["status"] != "committed" {
                    let mut out = Output::from(v);
                    out.code = 1;
                    return Ok(out);
                }
                Ok(Output::new(v, format!("released workspace {workspace}")))
            }
        }
    }
}
