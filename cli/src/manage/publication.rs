use crate::{Context, Output, Result, input};
use clap::Subcommand;
use hunin_core::records::CustomSchemas;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum Publication {
    /// publish evidence from an independent producer to an existing run
    Publish {
        #[arg(value_parser=["target","source","ready","deliver","gap","close","context","relationship","check"])]
        action: String,
        /// the action details as a json file or - for stdin
        details: PathBuf,
        #[arg(long)]
        run: String,
        /// required for source, ready, deliver, gap and close
        #[arg(long)]
        source: Option<String>,
    },
    /// contribute an output check with a stable id
    Check {
        #[arg(long)]
        run: String,
        #[arg(long)]
        id: String,
        #[arg(long)]
        scope: String,
        #[arg(value_parser=["passed","failed","missing"])]
        outcome: String,
    },
    /// inspect custom measurement schemas
    #[command(subcommand)]
    Schema(Schema),
}

#[derive(Subcommand)]
pub(crate) enum Schema {
    /// validate custom schema declarations and optionally one payload
    Validate {
        /// object of named schemas as a json file or - for stdin
        file: PathBuf,
        /// validate a single payload against this schema
        #[arg(long, requires = "payload")]
        name: Option<String>,
        /// payload as a json file or - for stdin
        #[arg(long, requires = "name")]
        payload: Option<PathBuf>,
    },
}

impl Publication {
    pub(crate) fn run(self, cx: &Context) -> Result<Output> {
        match self {
            Self::Publish {
                action,
                details,
                run,
                source,
            } => {
                let d = input(&details)?;
                publish(cx, &run, &action, source, d)
            }
            Self::Check {
                run,
                id,
                scope,
                outcome,
            } => publish(
                cx,
                &run,
                "check",
                None,
                json!({"id":id,"scope":scope,"outcome":outcome}),
            ),
            Self::Schema(Schema::Validate {
                file,
                name,
                payload,
            }) => {
                let schemas = CustomSchemas::parse(&input(&file)?)?;
                let mut text = format!(
                    "valid schemas · {}",
                    schemas
                        .iter()
                        .map(|(name, _)| name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                if let (Some(name), Some(path)) = (&name, payload) {
                    schemas.get(name).ok_or("unknown schema name")?.validate(
                        name,
                        0,
                        &input(&path)?,
                    )?;
                    text.push_str(&format!("\nvalid payload · {name}"));
                }
                Ok(Output::new(
                    json!({"status":"complete","data":{"schemas":schemas.declarations(),"validated_payload":name}}),
                    text,
                ))
            }
        }
    }
}

fn publish(
    cx: &Context,
    run: &str,
    action: &str,
    source: Option<String>,
    details: Value,
) -> Result<Output> {
    let with_source = matches!(action, "source" | "ready" | "deliver" | "gap" | "close");
    if with_source != source.is_some() {
        return Err("supply --source only for source, ready, deliver, gap and close".into());
    }
    let id = cx.reference("run", run)?["id"].clone();
    let mut args = json!({"action":action,"run":id,"details":details});
    if let Some(source) = source {
        args["source"] = json!(source);
    }
    let v = cx.call("publish", args)?;
    let summary = serde_json::to_string_pretty(&v["receipt"])?;
    Ok(Output::new(v, summary))
}
