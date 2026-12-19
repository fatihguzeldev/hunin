use super::{Context, Output, Result, clean, footer, label, page, reference};
use clap::Args;
use serde_json::{Value, json};
use std::fmt::Write;
use std::path::PathBuf;

#[derive(Args, Default)]
#[group(multiple = false)]
struct View {
    /// rank observed self weights separately by source and unit
    #[arg(long)]
    hotspots: bool,
    /// show observed paths leaf first
    #[arg(long)]
    stacks: bool,
    #[arg(long)]
    sources: bool,
    #[arg(long)]
    targets: bool,
    #[arg(long)]
    checks: bool,
    #[arg(long)]
    records: bool,
    /// open a single record from --source
    #[arg(long, requires = "source")]
    record: Option<String>,
    /// show lifecycle events from a source
    #[arg(long, requires = "source")]
    events: bool,
    /// inspect a committed delivery from --source
    #[arg(long, requires = "source")]
    delivery: Option<String>,
    /// select one retained quantity
    #[arg(long)]
    quantity: Option<String>,
}

#[derive(Args)]
pub(crate) struct Inspect {
    /// run id, entry:<id> or investigation:<id>
    id: String,
    #[command(flatten)]
    view: View,
    /// resolve the sampled stack of a single v8 record
    #[arg(long, requires = "record", group = "follow")]
    stack: bool,
    /// follow a single record's relationships
    #[arg(long,requires="record",value_parser=["forward","reverse"],group="follow")]
    links: Option<String>,
    /// read up to 4096 bytes of an oversized record at this byte offset
    #[arg(long, requires = "record", group = "follow")]
    offset: Option<u64>,
    /// resolve a generated zero-based line and column using a source map header record
    #[arg(long,requires="record",num_args=2,value_names=["LINE","COLUMN"],group="follow")]
    mapping: Vec<u32>,
    /// derive --quantity with an explicit json selection specification
    #[arg(long, requires = "quantity")]
    spec: Option<PathBuf>,
    /// filter records, events or profiles
    #[arg(long)]
    source: Option<String>,
    #[arg(long,requires_all=["source","records"])]
    schema: Option<String>,
    #[arg(long, requires = "records")]
    function: Option<String>,
    #[arg(long, requires = "records")]
    operation: Option<String>,
    #[arg(long, requires = "records")]
    location: Option<String>,
    #[arg(long, requires = "records")]
    subject: Option<String>,
    /// file with a json object of schema field filters
    #[arg(long, requires = "schema")]
    filter: Option<PathBuf>,
    /// rank hotspots or stacks in a background worker and return a request id
    #[arg(long)]
    detach: bool,
    /// number of hotspots or stacks per source
    #[arg(long,value_parser=clap::value_parser!(u8).range(1..=100))]
    limit: Option<u8>,
    #[arg(long,value_parser=clap::value_parser!(u16).range(1..))]
    page: Option<u16>,
}

impl Inspect {
    pub(super) fn run(self, cx: &Context) -> Result<Output> {
        let r = reference(cx, &self.id)?;
        let v = self.view;
        if v.hotspots || v.stacks {
            if self.page.is_some() {
                return Err("use --limit with a profile view".into());
            }
            if r["kind"] != "run" {
                return Err("profiles require a run".into());
            }
            if self.detach {
                let mut intent = json!({"kind":"profile","ref":r,"mode":if v.stacks {"stacks"} else {"hotspots"},"limit":self.limit.unwrap_or(10)});
                if let Some(source) = self.source {
                    intent["source"] = json!(source);
                }
                return cx.finish(cx.call("measure", json!({"intent":intent}))?, true);
            }
            let p = cx.project()?;
            let run = p.reference(r["id"].as_str().ok_or("missing run")?);
            let value = hunin_app::read::profiles::profiles(
                &p,
                &run,
                r["view"].as_u64().ok_or("missing view")?,
                self.source.as_deref(),
                v.stacks,
                self.limit.unwrap_or(10).into(),
            )?;
            let text = super::format_profiles(&value);
            return Ok(Output::new(value, text));
        }
        if self.detach {
            return Err("--detach requires --hotspots or --stacks".into());
        }
        if self.limit.is_some() {
            return Err("--limit requires --hotspots or --stacks".into());
        }
        if let Some(record) = v.record {
            if r["kind"] != "run" {
                return Err("record lookup requires a run".into());
            }
            let citation = json!({"kind":"record","id":record,"run":r["id"],"source":self.source,"view":r["view"]});
            let (action, details) = if self.stack {
                ("stack", json!({}))
            } else if let Some(direction) = self.links {
                ("links", json!({"direction":direction}))
            } else if let Some(offset) = self.offset {
                ("value", json!({"offset":offset,"length":4096}))
            } else if let [line, column] = self.mapping.as_slice() {
                ("mapping", json!({"line":line,"column":column}))
            } else {
                ("detail", json!({}))
            };
            let q = json!({"ref":citation,"action":action,"details":details});
            return Ok(Output::from(page(cx, "open", q, self.page.unwrap_or(1))?));
        }
        if self.source.is_some() && !v.events && !v.records && v.delivery.is_none() {
            return Err(
                "use --source with --delivery, --record, --records, --events, --hotspots or --stacks".into(),
            );
        }
        let action = if v.sources {
            "sources"
        } else if v.targets {
            "targets"
        } else if v.checks {
            "checks"
        } else if v.records {
            "records"
        } else if v.events {
            "events"
        } else if v.delivery.is_some() {
            "delivery"
        } else if v.quantity.is_some() {
            "select"
        } else {
            "detail"
        };
        let mut details = json!({});
        for (k, val) in [
            ("source", self.source),
            ("schema", self.schema),
            ("function", self.function),
            ("operation", self.operation),
            ("location", self.location),
            ("subject", self.subject),
            ("quantity", v.quantity),
            ("delivery", v.delivery),
        ] {
            if let Some(s) = val {
                details[k] = json!(s);
            }
        }
        if let Some(file) = self.spec {
            details["spec"] = crate::input(&file)?;
        }
        if let Some(file) = self.filter {
            details["filter"] = crate::input(&file)?;
        }
        let q = json!({"action":action,"ref":r,"details":details});
        let reply = page(cx, "open", q, self.page.unwrap_or(1))?;
        let data = &reply["data"];
        let mut text = String::new();
        if action == "detail" && r["kind"] == "run" {
            writeln!(text, "run {} · view {}", label(&r["id"]), r["view"])?;
            for effect in data["effects"].as_array().into_iter().flatten() {
                writeln!(
                    text,
                    "  {}  {}  {}",
                    label(&effect["ref"]["id"]),
                    label(&effect["action"]),
                    label(&effect["state"])
                )?;
            }
            for source in data["sources"].as_array().into_iter().flatten() {
                writeln!(text, "  source  {}", label(&source["id"]))?;
            }
            writeln!(text, "{}", serde_json::to_string_pretty(&data["original"])?)?;
            if !data["related"].is_null() && data["related"] != json!([]) {
                writeln!(text, "related {}", data["related"])?;
            }
        } else if action == "sources" {
            for s in data["sources"].as_array().into_iter().flatten() {
                writeln!(
                    text,
                    "{}  ready={} closed={} gaps={}",
                    label(&s["id"]),
                    s["ready"],
                    s["closed"],
                    s["gap_count"]
                )?;
                for schema in s["definition"]["schemas"].as_array().into_iter().flatten() {
                    writeln!(text, "  {} ({})", label(&schema["name"]), schema["version"])?;
                }
            }
            if text.is_empty() {
                text.push_str("no sources\n");
            }
        } else {
            writeln!(text, "{}", serde_json::to_string_pretty(data)?)?;
        }
        footer(&reply, &mut text);
        Ok(Output::new(reply, text))
    }
}

fn name(r: &Value) -> String {
    let mut name = clean(
        r["function"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("<unresolved>"),
    );
    if let Some(loc) = r["location"].as_str().filter(|s| !s.is_empty()) {
        name.push_str(&format!(" · {}", clean(loc)));
    }
    name
}

pub(crate) fn format_profiles(reply: &Value) -> String {
    let mut text = String::new();
    for source in reply["data"]["sources"].as_array().into_iter().flatten() {
        let _ = writeln!(text, "source {}", label(&source["source"]));
        if source["closed"] != true {
            text.push_str("  live source · observed through the selected view only\n");
        }
        if source["retention_complete"] == false {
            text.push_str("  incomplete retention\n");
        }
        for warning in source["warnings"].as_array().into_iter().flatten() {
            let _ = writeln!(text, "  warning · {}", label(warning));
        }
        for item in source["items"].as_array().into_iter().flatten() {
            if let Some(frames) = item["frames"].as_array() {
                let _ = writeln!(text, "  sample {} · leaf first", label(&item["sample"]));
                for f in frames {
                    let _ = writeln!(text, "    {}", name(f));
                }
                if item["truncated"] == true {
                    text.push_str("    … truncated\n");
                }
            } else {
                let _ = writeln!(
                    text,
                    "  {} · {} observed in total",
                    label(&item["unit"]),
                    item["total"]
                );
                for row in item["rows"].as_array().into_iter().flatten() {
                    let total = item["total"].as_f64().unwrap_or_default();
                    let share = if total > 0. {
                        format!(
                            "{:.1}%",
                            row["value"].as_f64().unwrap_or_default() / total * 100.
                        )
                    } else {
                        "—".into()
                    };
                    let _ = writeln!(
                        text,
                        "    {share:>7}   {:>10}   {}",
                        label(&row["value"]),
                        name(row)
                    );
                }
            }
        }
    }
    text
}
