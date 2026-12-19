mod knowledge;
mod methods;
mod publication;
pub(crate) use methods::method_ref;

use crate::{Context, Output, Result, input};
use clap::Subcommand;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum Manage {
    #[command(flatten)]
    Publication(publication::Publication),
    /// register and review reusable measurements
    #[command(subcommand)]
    Method(methods::Method),
    /// approve a local producer to run a specific measurement
    Bind(methods::Bind),
    /// revoke one local execution binding
    Unbind { revision: String },
    #[command(flatten)]
    Knowledge(knowledge::Knowledge),
    /// manage projects stored outside the checkout
    #[command(subcommand)]
    Project(Project),
    /// inspect storage, unresolved effects and scratch inventory
    Storage,
    /// advance or rebuild the project's search index
    #[command(subcommand)]
    Index(Index),
    /// discard one reviewed scratch area (see hunin storage)
    Cleanup {
        name: String,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        files: u64,
        #[arg(long)]
        bytes: u64,
    },
}

#[derive(Subcommand)]
pub(crate) enum Index {
    /// process the next batch of records
    Advance,
    /// start a replacement index, then advance it until complete
    Rebuild,
}

#[derive(Subcommand)]
pub(crate) enum Project {
    /// create a new empty project
    Create { name: String },
    /// list available projects
    List {
        #[arg(long)]
        cursor: Option<String>,
    },
    /// show the selected project's identity, metadata and revision
    Show,
    /// replace metadata at the reviewed revision
    Edit {
        /// json object file or - for stdin
        metadata: PathBuf,
        #[arg(long)]
        revision: u64,
    },
    /// remove from discovery, saving --json output for a possible purge
    Retire {
        #[arg(long)]
        revision: u64,
    },
    /// permanently delete the exact store named in a retirement receipt
    Purge {
        /// json from project retire --json, or - for stdin
        #[arg(long)]
        receipt: PathBuf,
    },
}

impl Manage {
    pub(crate) fn run(self, cx: &Context) -> Result<Output> {
        match self {
            Self::Publication(action) => action.run(cx),
            Self::Method(action) => action.run(cx),
            Self::Bind(action) => action.run(cx),
            Self::Unbind { revision } => {
                let v = cx.call(
                    "configure",
                    json!({"action":"unbind","details":{"binding_revision":revision}}),
                )?;
                Ok(Output::new(v, format!("unbound {revision}")))
            }
            Self::Knowledge(action) => action.run(cx),
            Self::Project(action) => action.run(cx),
            Self::Storage => {
                let v = cx.call("open", json!({"action":"storage"}))?;
                let text = serde_json::to_string_pretty(&v["data"]["storage"])?;
                Ok(Output::new(v, text))
            }
            Self::Index(action) => {
                let name = match action {
                    Index::Advance => "advance_index",
                    Index::Rebuild => "rebuild_index",
                };
                let v = cx.call("maintain", json!({"action":name}))?;
                let index = &v["receipt"]["index"];
                let summary = format!(
                    "index cutoff {} · {}",
                    index["cutoff"],
                    if index["complete"] == true {
                        "complete"
                    } else {
                        "more work pending, run hunin index advance"
                    }
                );
                Ok(Output::new(v, summary))
            }
            Self::Cleanup {
                name,
                revision,
                files,
                bytes,
            } => {
                let v = cx.call("maintain",json!({"action":"discard_scratch","details":{"revision":revision,"scratch":{"name":name,"files":files,"bytes":bytes}}}))?;
                Ok(Output::new(
                    v,
                    format!("discarded {name} · {files} files · {bytes} bytes"),
                ))
            }
        }
    }
}

impl Project {
    fn run(self, cx: &Context) -> Result<Output> {
        match self {
            Self::Create { name } => {
                let v = cx.call(
                    "configure",
                    json!({"action":"create_project","details":{"id":name}}),
                )?;
                Ok(Output::new(v, format!("created project {name}")))
            }
            Self::List { cursor } => {
                let mut args = json!({"catalog":"projects"});
                if let Some(cursor) = cursor {
                    args["cursor"] = json!(cursor);
                }
                let v = cx.call("find", args)?;
                let mut rows: Vec<_> = v["data"]["projects"]
                    .as_array()
                    .ok_or("missing projects")?
                    .iter()
                    .filter_map(|item| item["project"].as_str())
                    .map(String::from)
                    .collect();
                if rows.is_empty() {
                    rows.push("no projects".into());
                }
                if let Some(c) = v["data"]["cursor"].as_str() {
                    rows.push(format!("more · hunin project list --cursor {c}"));
                }
                Ok(Output::new(v, rows.join("\n")))
            }
            Self::Show => {
                let p = cx.project()?;
                let revision = p.revision()?;
                let metadata = p.metadata()?;
                let text = format!(
                    "{} · revision {}\n{}\n{}",
                    p.id(),
                    revision,
                    p.directory().display(),
                    serde_json::to_string_pretty(&metadata)?
                );
                Ok(Output::new(
                    json!({"status":"complete","project":p.binding(),"view":revision,"data":{"metadata":metadata,"directory":p.directory()}}),
                    text,
                ))
            }
            Self::Edit { metadata, revision } => {
                let v=cx.call("configure",json!({"action":"edit_project","details":{"revision":revision,"metadata":input(&metadata)?}}))?;
                let summary = format!("updated metadata · revision {}", v["receipt"]["revision"]);
                Ok(Output::new(v, summary))
            }
            Self::Retire { revision } => {
                let v = cx.call(
                    "maintain",
                    json!({"action":"retire_project","details":{"revision":revision}}),
                )?;
                // keep the complete binding available even when stdout is a terminal.
                Ok(Output::from(v))
            }
            Self::Purge { receipt } => {
                let v = input(&receipt)?;
                let r = &v["receipt"];
                if v["status"] != "committed"
                    || r["action"] != "retire_project"
                    || !v["project"].is_object()
                {
                    return Err("expected the complete result of project retire --json".into());
                }
                let result=cx.call("maintain",json!({"project":v["project"],"action":"purge_retired","details":{"retirement":r["retirement"],"revision":r["revision"]}}))?;
                Ok(Output::new(result, "purged retired project"))
            }
        }
    }
}

fn saved(cx: &Context, args: Value) -> Result<Output> {
    let reply = cx.call("save", args)?;
    let r = &reply["receipt"];
    let mut rows = vec![];
    if let Some(id) = r["investigation"].as_str() {
        rows.push(format!("investigation {id}"));
    }
    for e in r["entries"].as_array().into_iter().flatten() {
        if let Some(id) = e["id"].as_str() {
            rows.push(format!("{} {id}", e["kind"].as_str().unwrap_or("entry")));
        }
    }
    if rows.is_empty() {
        return Ok(Output::from(reply));
    }
    Ok(Output::new(reply, rows.join("\n")))
}

fn catalog(cx: &Context, name: &str, cursor: Option<String>) -> Result<Output> {
    let q = match cursor {
        Some(c) => json!({"cursor":c}),
        None => json!({"catalog":name,"mode":"browse"}),
    };
    let v = cx.call("find", q)?;
    let mut lines = vec![];
    for item in v["data"]["items"].as_array().ok_or("missing catalog")? {
        let label = item["name"]
            .as_str()
            .or_else(|| item["definition"]["key"].as_str())
            .unwrap_or("");
        lines.push(format!(
            "{}  {label}",
            item["ref"]["id"].as_str().ok_or("missing citation")?
        ));
    }
    if v["status"] != "complete" {
        lines.push(format!("incomplete · {}", v["reasons"]));
    }
    if lines.is_empty() {
        lines.push(format!("no {name}"));
    }
    if let Some(c) = v["cursor"].as_str() {
        lines.push(format!("more · --cursor {c}"));
    }
    Ok(Output::new(v, lines.join("\n")))
}
