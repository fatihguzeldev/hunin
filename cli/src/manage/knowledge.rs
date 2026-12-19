use super::{catalog, saved};
use crate::{Context, Output, Result, input};
use base64::{Engine, engine::general_purpose::STANDARD};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{fs::File, io::Read, path::PathBuf};

#[derive(Subcommand)]
pub(crate) enum Knowledge {
    /// organize evidence and resume previous work
    #[command(subcommand)]
    Investigation(Investigation),
    /// annotate a run, investigation or search key
    Note(Statement),
    /// record an open question in an investigation
    Question(Statement),
    /// retain a scoped requirement for later assessments
    Requirement {
        #[command(flatten)]
        statement: Statement,
        #[arg(long)]
        scope: String,
    },
    /// propose a hypothesis or an evidence-backed interpretation
    Claim {
        #[command(flatten)]
        statement: Statement,
        #[arg(long, default_value="hypothesis",value_parser=["hypothesis","interpretation"])]
        basis: String,
        /// conditions that must hold for this claim (repeatable)
        #[arg(long)]
        requires: Vec<String>,
    },
    /// record a decision in an investigation
    Decision {
        #[command(flatten)]
        statement: Statement,
        #[arg(long, default_value="proposed",value_parser=["proposed","accepted","rejected","withdrawn"])]
        state: String,
        /// required for any decision beyond a proposal
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        requires: Vec<String>,
    },
    /// retain a verified selection from its pinned calculation
    Selection(Contribution),
    /// retain declared conditions and explicitly missing facts
    Snapshot(Contribution),
    /// contribute several entries atomically (json file or - for stdin)
    Batch { file: PathBuf },
    /// retain bytes, register a locator or materialize verified bytes
    Artifact {
        file: PathBuf,
        #[arg(
            long,
            required_unless_present = "materialize",
            conflicts_with = "materialize"
        )]
        format: Option<String>,
        /// record the digest and locator without storing the bytes
        #[arg(long, conflicts_with = "materialize")]
        locator: Option<String>,
        /// verify and retain bytes against an existing external entry
        #[arg(long, value_name = "ENTRY")]
        materialize: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum Investigation {
    /// create an investigation without starting a run
    Create { name: String },
    /// browse investigations
    List {
        #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u16).range(1..))]
        page: u16,
    },
    /// resume an investigation or show changes since a project revision
    Open {
        id: String,
        #[arg(long,value_parser=["effects","disputes","disposition","questions","evidence"],conflicts_with="since")]
        section: Option<String>,
        #[arg(long)]
        since: Option<u64>,
        #[arg(long,value_parser=clap::value_parser!(u16).range(1..))]
        page: Option<u16>,
    },
}

#[derive(Args)]
pub(crate) struct Contribution {
    /// body as a json object file or - for stdin
    file: PathBuf,
    #[arg(long)]
    investigation: Option<String>,
}

#[derive(Args)]
pub(crate) struct Statement {
    text: String,
    /// home investigation (required for questions and decisions)
    #[arg(long)]
    investigation: Option<String>,
    /// annotate this run
    #[arg(long)]
    run: Option<String>,
    /// add an exact search key such as symbol=rasterize
    #[arg(long, value_name = "KIND=KEY")]
    selector: Vec<String>,
    /// cite a supporting entry
    #[arg(long, value_name = "ENTRY")]
    supports: Vec<String>,
    /// revise a prior entry, preserving the original
    #[arg(long, value_name = "ENTRY", requires = "revision_reason")]
    replaces: Option<String>,
    #[arg(long, requires = "replaces")]
    revision_reason: Option<String>,
}

impl Statement {
    fn save(self, cx: &Context, kind: &str, mut body: Value) -> Result<Output> {
        if matches!(kind, "decision" | "question") && self.investigation.is_none() {
            return Err("supply --investigation for a decision or question".into());
        }
        body["text"] = json!(self.text);
        let mut args = json!({"kind":kind,"body":body});
        if let Some(home) = self.investigation {
            args["investigation"] = cx.reference("investigation", &home)?["id"].clone();
        }
        let mut links = vec![];
        if let Some(id) = self.run {
            links.push(json!({"role":"on","ref":cx.reference("run",&id)?}));
        }
        for id in self.supports {
            links.push(json!({"role":"supports","ref":cx.reference("entry",&id)?}));
        }
        let mut selectors = vec![];
        for item in self.selector {
            let (kind, key) = item.split_once('=').ok_or("expected --selector kind=key")?;
            selectors.push(json!({"kind":kind,"key":key}));
        }
        if let Some(id) = self.replaces {
            args["replaces"] = json!([cx.reference("entry", &id)?]);
            args["revision_reason"] = json!(self.revision_reason);
        } else if links.is_empty() && selectors.is_empty() && args["investigation"].is_null() {
            return Err(
                "supply --run, --investigation, --supports or --selector to anchor this entry"
                    .into(),
            );
        }
        args["links"] = json!(links);
        args["selectors"] = json!(selectors);
        saved(cx, args)
    }
}

impl Knowledge {
    pub(crate) fn run(self, cx: &Context) -> Result<Output> {
        match self {
            Self::Investigation(Investigation::Create { name }) => saved(
                cx,
                json!({"kind":"inquiry","body":{"name":name,"metadata":{}}}),
            ),
            Self::Investigation(Investigation::List { page }) => {
                catalog(cx, "investigations", page)
            }
            Self::Investigation(Investigation::Open {
                id,
                section,
                since,
                page,
            }) => {
                let r = cx.reference("investigation", &id)?;
                let mut d = json!({});
                if let Some(name) = &section {
                    d["section"] = json!(name);
                    d["mode"] = json!("browse");
                }
                if let Some(since) = since {
                    d["since"] = json!(since);
                }
                let action = if since.is_some() { "refresh" } else { "resume" };
                let args = json!({"ref":r,"action":action,"details":d});
                if section.is_some() || since.is_some() {
                    return crate::reads::list(crate::reads::page(
                        cx,
                        "open",
                        args,
                        page.unwrap_or(1),
                    )?);
                }
                if page.is_some() {
                    return Err("--page needs --section or --since".into());
                }
                let v = cx.call("open", args)?;
                let data = &v["data"];
                let mut lines = vec![format!(
                    "{} · revision {}",
                    data["name"].as_str().unwrap_or(&id),
                    v["view"]
                )];
                for name in data["order"]
                    .as_array()
                    .ok_or("missing investigation sections")?
                    .iter()
                    .filter_map(Value::as_str)
                {
                    let part = &data[name];
                    for item in part["items"].as_array().into_iter().flatten() {
                        let item_id = item["ref"]["id"].as_str().unwrap_or("");
                        let label = item["text"]
                            .as_str()
                            .or_else(|| item["state"].as_str())
                            .unwrap_or("");
                        lines.push(format!("{name:<12}  {item_id}  {label}"));
                    }
                    if part["search"] == "partial" || part["more"] != "no" {
                        lines.push(format!(
                            "more · hunin investigation open {id} --section {name}"
                        ));
                    }
                }
                Ok(Output::new(v, lines.join("\n")))
            }
            Self::Note(s) => s.save(cx, "note", json!({})),
            Self::Question(s) => s.save(cx, "question", json!({"state":"open"})),
            Self::Requirement { statement, scope } => {
                statement.save(cx, "requirement", json!({"scope":scope}))
            }
            Self::Claim {
                statement,
                basis,
                requires,
            } => statement.save(cx, "claim", json!({"basis":basis,"requires":requires})),
            Self::Decision {
                statement,
                state,
                reason,
                requires,
            } => {
                let mut b = json!({"state":state,"requires":requires});
                if let Some(reason) = reason {
                    b["reason"] = json!(reason);
                }
                statement.save(cx, "decision", b)
            }
            Self::Selection(item) => item.save(cx, "selection"),
            Self::Snapshot(item) => item.save(cx, "snapshot"),
            Self::Batch { file } => saved(cx, json!({"kind":"batch","body":input(&file)?})),
            Self::Artifact {
                file,
                format,
                locator,
                materialize,
            } => {
                let mut bytes = vec![];
                let limit = if locator.is_some() {
                    16 * 1024 * 1024
                } else {
                    40 * 1024
                };
                File::open(file)?.take(limit + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > limit {
                    return Err(format!("artifact exceeds {limit} bytes").into());
                }
                let mut b = json!({"bytes":STANDARD.encode(&bytes)});
                let kind = if let Some(id) = materialize {
                    b["artifact"] = cx.reference("entry", &id)?;
                    "materialize"
                } else {
                    b["format"] = json!(format);
                    if let Some(locator) = locator {
                        b["locator"] = json!(locator);
                    }
                    "artifact"
                };
                saved(cx, json!({"kind":kind,"body":b}))
            }
        }
    }
}

impl Contribution {
    fn save(self, cx: &Context, kind: &str) -> Result<Output> {
        let mut args = json!({"kind":kind,"body":input(&self.file)?});
        if let Some(id) = self.investigation {
            args["investigation"] = cx.reference("investigation", &id)?["id"].clone();
        }
        saved(cx, args)
    }
}
