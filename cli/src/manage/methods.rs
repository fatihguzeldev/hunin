use super::{catalog, saved};
use crate::{Context, Output, Result, input};
use clap::{Args, Subcommand};
use hunin_core::knowledge::Store;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum Method {
    /// browse retained measurement definitions
    List {
        #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u16).range(1..))]
        page: u16,
    },
    /// show the current method and its entry id
    Show { key: String },
    /// register a definition, or a full direct, manifest or from_run request body
    Register {
        /// json file or - for stdin
        file: PathBuf,
        /// expected current entry when revising a definition
        #[arg(long)]
        previous: Option<String>,
    },
    /// preview a definition derived from a run without registering it
    Preview {
        key: String,
        #[arg(long)]
        run: String,
        /// json object supplying missing fields in the derived method
        #[arg(long)]
        additions: Option<PathBuf>,
    },
    /// retire a method only if the reviewed entry is still current
    Retire {
        key: String,
        #[arg(long)]
        previous: String,
    },
}

pub(crate) fn method_ref(cx: &Context, key: &str) -> Result<Value> {
    let p = cx.project()?;
    let view = p.revision()?;
    let head = Store::new(p).head(key, view)?.ok_or("unknown method")?;
    if head["body"]["action"] != "register" {
        return Err("method retired".into());
    }
    Ok(json!({"kind":"entry","id":head["entry_id"],"view":view}))
}

impl Method {
    pub(crate) fn run(self, cx: &Context) -> Result<Output> {
        match self {
            Self::List { page } => catalog(cx, "capabilities", page),
            Self::Show { key } => {
                let r = super::method_ref(cx, &key)?;
                let v = cx.call("open", json!({"ref":r}))?;
                let text = format!(
                    "{} · {}\n{}",
                    key,
                    r["id"].as_str().ok_or("missing entry id")?,
                    serde_json::to_string_pretty(&v["data"]["original"]["body"])?
                );
                Ok(Output::new(v, text))
            }
            Self::Register { file, previous } => {
                let mut body = input(&file)?;
                if body.get("origin").is_none() {
                    body = json!({"origin":"direct","method":body});
                }
                if let Some(id) = previous {
                    if body.get("previous").is_some() {
                        return Err("specify previous once, in the file or with --previous".into());
                    }
                    body["previous"] = cx.reference("entry", &id)?;
                } else if body.get("previous").is_none() {
                    body["previous"] = Value::Null;
                }
                saved(cx, json!({"kind":"method","body":body}))
            }
            Self::Preview {
                key,
                run,
                additions,
            } => {
                let mut from = json!({"run":cx.reference("run",&run)?});
                if let Some(file) = additions {
                    from["additions"] = input(&file)?;
                }
                let v = cx.call("plan", json!({"key":key,"from_run":from}))?;
                Ok(Output::from(v))
            }
            Self::Retire { key, previous } => {
                let r = cx.reference("entry", &previous)?;
                saved(
                    cx,
                    json!({"kind":"retire_method","body":{"key":key,"previous":r}}),
                )
            }
        }
    }
}

#[derive(Args)]
pub(crate) struct Bind {
    /// registered method name
    #[arg(required_unless_present="details",requires_all=["case","producer"])]
    key: Option<String>,
    #[arg(long)]
    case: Option<String>,
    /// configured local producer name
    #[arg(long)]
    producer: Option<String>,
    /// bind details for a staged sdk workspace or one-off proposal (json file or -)
    #[arg(long, conflicts_with_all=["key","case","producer"])]
    details: Option<PathBuf>,
}

impl Bind {
    pub(crate) fn run(self, cx: &Context) -> Result<Output> {
        let details = if let Some(path) = self.details {
            input(&path)?
        } else {
            let key = self.key.ok_or("expected method key")?;
            let r = super::method_ref(cx, &key)?;
            json!({"producer":self.producer,"definition":r,"case":self.case})
        };
        let v = cx.call("configure", json!({"action":"bind","details":details}))?;
        let rev = v["receipt"]["binding_revision"]
            .as_str()
            .ok_or("missing binding revision")?;
        let text = format!("bound {rev}");
        Ok(Output::new(v, text))
    }
}
