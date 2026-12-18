//! Discovery over immutable evidence. Maintenance never runs on a reader.
use super::Store;
use crate::project::{Error, Result};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS search_state(
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), generation INTEGER NOT NULL,
 cutoff INTEGER NOT NULL, building INTEGER NOT NULL, floor INTEGER NOT NULL,
 ceiling INTEGER NOT NULL, part INTEGER NOT NULL, rev INTEGER NOT NULL,
 position INTEGER NOT NULL, skip INTEGER NOT NULL) STRICT;
INSERT OR IGNORE INTO search_state VALUES(1,0,0,0,0,0,0,0,0,0);
CREATE TABLE IF NOT EXISTS search_postings(
 generation INTEGER NOT NULL, tag TEXT NOT NULL, key TEXT NOT NULL, revision INTEGER NOT NULL,
 kind TEXT NOT NULL, run TEXT NOT NULL, source TEXT NOT NULL, id TEXT NOT NULL,
 PRIMARY KEY(generation,tag,key,revision DESC,kind,run,source,id)) WITHOUT ROWID, STRICT;
CREATE INDEX IF NOT EXISTS search_reverse ON search_postings(generation,kind,run,source,id,revision);
CREATE INDEX IF NOT EXISTS search_records ON records(revision);
CREATE INDEX IF NOT EXISTS search_run_records ON records(run,revision DESC,source,id);
CREATE INDEX IF NOT EXISTS search_contexts ON contexts(revision);
CREATE INDEX IF NOT EXISTS search_runs ON runs(created_revision);
CREATE INDEX IF NOT EXISTS search_run_names ON runs(created_revision DESC,id);
CREATE INDEX IF NOT EXISTS search_inquiries ON investigations(created_revision DESC,id);
CREATE INDEX IF NOT EXISTS search_entries ON knowledge_entries(revision);
CREATE INDEX IF NOT EXISTS search_associations ON knowledge_entries(revision) WHERE kind='association';
CREATE INDEX IF NOT EXISTS search_entry_names ON knowledge_entries(revision DESC,id);
CREATE INDEX IF NOT EXISTS search_launches ON control_requests(created_revision);
CREATE INDEX IF NOT EXISTS search_source_declarations_v2 ON sources(created_revision);
CREATE INDEX IF NOT EXISTS search_source_changes ON sources(cutoff);
CREATE INDEX IF NOT EXISTS search_deliveries ON source_events(revision);
CREATE INDEX IF NOT EXISTS search_relations ON relationships(revision);
CREATE INDEX IF NOT EXISTS search_edges ON knowledge_edges(kind,run,source,id,entry);
";

pub fn validate_selector(selector: &Value) -> Result<()> {
    let valid = matches!(
        selector["kind"].as_str(),
        Some(
            "operation"
                | "test"
                | "artifact"
                | "location"
                | "symbol"
                | "subject"
                | "metric"
                | "schema"
                | "capability"
        )
    ) && selector["key"].as_str().is_some_and(|key| {
        key.len() <= 512 && !key.trim().is_empty() && !key.chars().any(char::is_control)
    }) && selector.as_object().is_some_and(|o| o.len() == 2);
    if !valid {
        return Err(Error::Invalid("invalid knowledge selector".into()));
    }
    Ok(())
}

mod index;
pub use index::Progress;

type Keys = BTreeSet<(String, String)>;

fn keys(kind: &str, data: &Value) -> Keys {
    let mut pairs = Keys::new();
    let mut add = |tag: &str, key: &Value| {
        if validate_selector(&json!({"kind":tag,"key":key})).is_ok() {
            pairs.insert((tag.to_owned(), key.as_str().unwrap().to_owned()));
        }
    };
    if matches!(kind, "entry" | "run") {
        for pair in data["selectors"].as_array().into_iter().flatten() {
            add(pair["kind"].as_str().unwrap_or_default(), &pair["key"]);
        }
    }
    match kind {
        "source" => {
            for name in data["definition"]["metadata"]["hunin_custom_schemas"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.keys())
            {
                add("schema", &json!(name));
            }
        }
        "record" | "context" => {
            add("subject", &data["subject"]);
            if kind == "record" {
                if data["custom_schema"] == true {
                    add("schema", &data["schema"]);
                }
                add("symbol", &data["function"]);
                add("operation", &data["operation"]);
                add("location", &data["location"]);
                add("location", &data["payload"]["file"]);
                if data["schema"] == "sdk.event" && data["schema_version"] == 1 {
                    add("metric", &data["payload"]["name"]);
                }
            }
        }
        "entry" => {
            let body = &data["body"];
            match data["kind"].as_str() {
                Some("capability") => {
                    let def = &body["definition"];
                    add("capability", def.get("key").unwrap_or(&body["key"]));
                    add("operation", &def["operation"]);
                    for name in def["schemas"]
                        .as_object()
                        .into_iter()
                        .flat_map(|m| m.keys())
                    {
                        add("schema", &json!(name));
                    }
                    for name in def["quantities"]
                        .as_object()
                        .into_iter()
                        .flat_map(|q| q.keys())
                    {
                        add("metric", &json!(name));
                    }
                }
                Some("artifact") => {
                    if let Some(hash) = body["sha256"].as_str() {
                        add("artifact", &json!(format!("sha256:{hash}")));
                    }
                }
                Some("snapshot") => add(
                    body["subject"]["kind"].as_str().unwrap_or_default(),
                    &body["subject"]["key"],
                ),
                Some("selection") => add("metric", &body["meaning"]["quantity"]),
                _ => {}
            }
        }
        _ => {}
    }
    pairs
}

mod reader;
pub use reader::{Access, CalculationBudget, Reader, session_key};
mod page;
use reader::{Frame, invalid, size};
mod continuity;
mod inspect;
mod open;
mod rank;
mod search;
mod spelling;
