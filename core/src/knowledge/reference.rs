//! resolve a single typed reference against its original publication boundary.
use super::{Store, check_view, invalid, one, string, unavailable};
use crate::{control::CALLER, project::Result};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

// return the original payload. mutable fields are visible only with a
// transition proving that they had already been published at this view.
pub(super) fn resolve(db: &Connection, r: &Value) -> Result<Value> {
    let view = r["view"].as_u64().ok_or_else(|| invalid("view"))?;
    check_view(db, view)?;
    let id = string(r, "id")?;
    let run = || string(r, "run");
    let result = match string(r, "kind")? {
        "entry" => one(
            db,
            "SELECT body FROM knowledge_entries WHERE id=? AND revision<=?",
            params![id, view],
        ),
        "request" => one(
            db,
            "SELECT body FROM knowledge_controls
             WHERE caller=? AND id=? AND revision<=? ORDER BY revision DESC LIMIT 1",
            params![r["caller"].as_str().unwrap_or(CALLER), id, view],
        ),
        "investigation" => one(
            db,
            "SELECT json_object(
                 'id',id,'name',name,'metadata',json(metadata),
                 'revision',nullif(created_revision,0))
             FROM investigations WHERE id=?
               AND coalesce(nullif(created_revision,0),(SELECT migration FROM knowledge_meta))<=?",
            params![id, view],
        ),
        "run" => one(
            db,
            "SELECT json_object(
                 'id',id,'investigation',investigation,'conditions',json(conditions),
                 'revision',nullif(created_revision,0),'created_at_ms',created_at_ms,'label',label)
             FROM runs WHERE id=?
               AND coalesce(nullif(created_revision,0),(SELECT migration FROM knowledge_meta))<=?",
            params![id, view],
        ),
        "target" => one(
            db,
            "SELECT json_object(
                 'id',id,'identity',json(identity),'owned',json(iif(owned,'true','false')),
                 'revision',nullif(created_revision,0))
             FROM targets WHERE run=? AND id=?
               AND coalesce(nullif(created_revision,0),(SELECT migration FROM knowledge_meta))<=?",
            params![run()?, id, view],
        ),
        "source" => one(
            db,
            "SELECT json_object(
                 'id',id,'definition',json(definition),
                 'revision',nullif(created_revision,0),
                 'closed',json(iif(cutoff<=?3,'true','false')),'cutoff',iif(cutoff<=?3,cutoff,NULL),
                 'outcome',json(iif(cutoff<=?3,outcome,NULL)))
             FROM sources WHERE run=?1 AND id=?2
               AND coalesce(nullif(created_revision,0),(SELECT migration FROM knowledge_meta))<=?3",
            params![run()?, id, view],
        ),
        "source_event" => one(
            db,
            "SELECT body FROM source_events WHERE run=? AND source=? AND kind=? AND id=? AND revision<=?",
            params![
                run()?,
                string(r, "source")?,
                string(r, "event_kind")?,
                id,
                view
            ],
        ),
        "record" => one(
            db,
            "SELECT body FROM records WHERE run=? AND source=? AND id=? AND revision<=?",
            params![run()?, string(r, "source")?, id, view],
        ),
        "context" => one(
            db,
            "SELECT body FROM contexts WHERE run=? AND id=? AND revision<=?",
            params![run()?, id, view],
        ),
        "relationship" => one(
            db,
            "SELECT body FROM relationships WHERE run=? AND id=? AND revision<=?",
            params![run()?, id, view],
        ),
        _ => Err(invalid("reference kind")),
    }?;
    result.ok_or_else(unavailable)
}

impl Store {
    pub fn resolve(&self, reference: &Value) -> Result<Value> {
        self.authorize(reference)?;
        self.read(|db| resolve(db, reference))
    }

    pub fn entry(&self, id: &str, view: u64) -> Result<Value> {
        self.resolve(&json!({"kind":"entry","id":id,"view":view}))
    }
}
