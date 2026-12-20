use crate::{Context, Output, Result};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::fmt::Write;
use std::path::PathBuf;

mod compare;
mod inspect;
pub(crate) use inspect::format_profiles;

#[derive(Subcommand)]
pub(crate) enum Reads {
    /// browse retained runs, requests or contributions
    History {
        #[arg(default_value="runs", value_parser=["runs","requests","groups","receipts","history","investigations","capabilities"])]
        catalog: String,
        #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u16).range(1..))]
        page: u16,
    },
    /// find evidence by one indexed key
    Find(Box<Find>),
    /// inspect a retained run without starting another measurement
    Inspect(Box<inspect::Inspect>),
    /// compare two sets of retained trials on the same quantity
    Compare(compare::Compare),
    /// divide two retained selection entries (id or id@revision)
    Ratio {
        numerator: String,
        denominator: String,
        #[arg(long)]
        unit: String,
    },
    /// group retained selection entries by a condition in a specified order
    Series {
        #[arg(required = true)]
        entries: Vec<String>,
        #[arg(long)]
        by: String,
        /// json array of ordered condition values, or - for stdin
        #[arg(long)]
        order: PathBuf,
    },
    /// assess retained evidence against a target snapshot
    Assess {
        /// run id, entry:<id> or investigation:<id>
        id: String,
        /// target snapshot as json, or - for stdin
        #[arg(long)]
        target: PathBuf,
        #[arg(long = "use", required = true)]
        uses: Vec<String>,
    },
    /// export up to 64 pinned citations with evidence as json on stdout
    Export {
        /// run id or entry:<id> or investigation:<id>
        #[arg(required_unless_present = "refs", conflicts_with = "refs")]
        ids: Vec<String>,
        /// file containing a json array of typed references, or - for stdin
        #[arg(long)]
        refs: Option<PathBuf>,
    },
}

#[derive(Args)]
#[group(required = true, multiple = false)]
struct Selector {
    #[arg(long)]
    symbol: Option<String>,
    #[arg(long)]
    operation: Option<String>,
    #[arg(long)]
    location: Option<String>,
    #[arg(long)]
    test: Option<String>,
    #[arg(long)]
    subject: Option<String>,
    #[arg(long)]
    artifact: Option<String>,
    #[arg(long)]
    metric: Option<String>,
    #[arg(long)]
    schema: Option<String>,
    #[arg(long)]
    capability: Option<String>,
}

#[derive(Args)]
pub(crate) struct Find {
    #[command(flatten)]
    selector: Selector,
    #[arg(long="match", default_value="exact",value_parser=["exact","text","fuzzy"])]
    matching: String,
    #[arg(long, default_value="history",value_parser=["history","investigations","capabilities"])]
    scope: String,
    #[arg(long)]
    run: Option<String>,
    #[arg(long)]
    investigation: Option<String>,
    #[arg(long, requires = "run")]
    source: Option<String>,
    #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u16).range(1..))]
    page: u16,
}

impl Find {
    fn query(self, cx: &Context) -> Result<Value> {
        let s = self.selector;
        let (kind, key) = [
            ("symbol", s.symbol),
            ("operation", s.operation),
            ("location", s.location),
            ("test", s.test),
            ("subject", s.subject),
            ("artifact", s.artifact),
            ("schema", s.schema),
            ("metric", s.metric),
            ("capability", s.capability),
        ]
        .into_iter()
        .find_map(|(kind, key)| Some((kind, key?)))
        .ok_or("choose a selector")?;
        let mut q = json!({"selector":{"kind":kind,"key":key},"match":self.matching,"scope":self.scope,"mode":"browse"});
        for (kind, id) in [("run", self.run), ("investigation", self.investigation)] {
            if let Some(id) = id {
                q["filters"][kind] = cx.reference(kind, &id)?["id"].clone();
            }
        }
        if let Some(source) = self.source {
            q["filters"]["source"] = json!(source);
        }
        page(cx, "find", q, self.page)
    }
}

// continuations are authenticated with a process-local key. walk within this
// invocation rather than print a cursor that expires on exit.
pub(crate) fn page(cx: &Context, verb: &str, query: Value, number: u16) -> Result<Value> {
    let mut reply = cx.call(verb, query)?;
    for _ in 1..number {
        let cursor = reply["cursor"]
            .as_str()
            .ok_or("no further page in this result")?;
        reply = cx.call(verb, json!({"cursor":cursor}))?;
    }
    if reply
        .as_object_mut()
        .and_then(|r| r.remove("cursor"))
        .is_some()
    {
        reply["next_page"] = json!(u32::from(number) + 1);
    }
    Ok(reply)
}

fn reference(cx: &Context, id: &str) -> Result<Value> {
    let (kind, key) = id.split_once(':').unwrap_or(("run", id));
    if !matches!(kind, "run" | "entry" | "investigation") {
        return Err("expected a run, entry or investigation reference".into());
    }
    cx.reference(kind, key)
}

impl Reads {
    pub(crate) fn run(self, cx: &Context) -> Result<Output> {
        match self {
            Self::History { catalog, page: n } => list(page(
                cx,
                "find",
                json!({"catalog":catalog,"mode":"browse"}),
                n,
            )?),
            Self::Find(args) => list(args.query(cx)?),
            Self::Inspect(args) => args.run(cx),
            Self::Compare(args) => args.run(cx),
            Self::Ratio {
                numerator,
                denominator,
                unit,
            } => {
                let details = json!({"numerator":cx.reference("entry",&numerator)?,"denominator":cx.reference("entry",&denominator)?,"unit":unit});
                Ok(cx
                    .call("open", json!({"action":"ratio","details":details}))?
                    .into())
            }
            Self::Series { entries, by, order } => {
                let inputs = entries
                    .iter()
                    .map(|id| cx.reference("entry", id))
                    .collect::<Result<Vec<_>>>()?;
                let details = json!({"by":by,"order":crate::input(&order)?,"inputs":inputs});
                Ok(cx
                    .call("open", json!({"action":"series","details":details}))?
                    .into())
            }
            Self::Assess { id, target, uses } => {
                let args = json!({"action":"assess","ref":reference(cx,&id)?,"use":uses,"target":crate::input(&target)?});
                Ok(cx.call("open", args)?.into())
            }
            Self::Export { ids, refs } => {
                let refs = match refs {
                    Some(path) => crate::input(&path)?,
                    None => Value::Array(
                        ids.iter()
                            .map(|id| reference(cx, id))
                            .collect::<Result<Vec<_>>>()?,
                    ),
                };
                let value = cx.call("open", json!({"action":"export","details":{"refs":refs}}))?;
                let text = serde_json::to_string_pretty(&value)?;
                Ok(Output::new(value, text))
            }
        }
    }
}

fn clean(s: &str) -> String {
    s.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

pub(crate) fn label(v: &Value) -> String {
    v.as_str().map(clean).unwrap_or_else(|| v.to_string())
}

fn footer(v: &Value, text: &mut String) {
    if v["status"] == "incomplete" {
        let _ = writeln!(text, "incomplete · {}", v["reasons"]);
        if v["reasons"].as_array().is_some_and(|a| {
            a.iter()
                .any(|item| item.as_str().is_some_and(|reason| reason.contains("index")))
        }) {
            text.push_str("run hunin index advance to index more evidence\n");
        }
    }
    if let Some(next) = v["next_page"].as_u64() {
        let _ = writeln!(text, "more · --page {next}");
    }
}

pub(crate) fn list(v: Value) -> Result<Output> {
    let Some(rows) = v["data"]["items"].as_array() else {
        return Ok(Output::from(v));
    };
    let mut text = String::new();
    if rows.is_empty() {
        if v["status"] == "incomplete" {
            text.push_str("no matches in the available portion\n");
        } else {
            text.push_str("no matches\n");
        }
    }
    for row in rows {
        let r = &row["ref"];
        if let (Some(kind), Some(id)) = (r["kind"].as_str(), r["id"].as_str()) {
            let id = if matches!(kind, "run" | "investigation")
                && id.len() == 32
                && id.bytes().all(|b| b.is_ascii_hexdigit())
            {
                &id[..8]
            } else {
                id
            };
            write!(text, "{kind:<15} {:<10}", clean(id))?;
            if let Some(key) = row["definition"]["key"].as_str() {
                write!(text, "  {}", clean(key))?;
            }
            if kind == "entry" && row["kind"].is_string() {
                write!(text, "  {}", label(&row["kind"]))?;
            }
            for k in [
                "text",
                "label",
                "name",
                "action",
                "state",
                "origin",
                "schema",
                "disposition",
                "summary",
                "match",
                "investigation",
                "run",
                "source",
            ] {
                let value = row.get(k).filter(|v| v.is_string()).unwrap_or(&r[k]);
                if value.is_string() {
                    write!(text, "  {k} {}", label(value))?;
                }
            }
            writeln!(text)?;
        } else if let Some(selector) = row.get("selector") {
            writeln!(
                text,
                "suggestion · {} {}  ({})",
                label(&selector["kind"]),
                label(&selector["key"]),
                label(&row["reason"])
            )?;
        } else {
            writeln!(text, "{row}")?;
        }
    }
    footer(&v, &mut text);
    Ok(Output::new(v, text))
}
