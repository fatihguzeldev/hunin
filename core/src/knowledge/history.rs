//! exact history at a selected revision. search ranking and pagination live in retrieval.
use super::{Store, check_view, one, resolve, string, unavailable};
use crate::project::{Error, Reference, Result};
use rusqlite::{Connection, OptionalExtension, Params, params};
use serde_json::{Value, json};

fn many(db: &Connection, sql: &str, args: impl Params) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query(args)?;
    let mut items = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let raw: String = row.get(0)?;
        bytes += raw.len();
        if bytes > 4 * 1024 * 1024 || items.len() == 2048 {
            return Err(Error::Limit("narrow the knowledge history".into()));
        }
        items.push(serde_json::from_str(&raw)?);
    }
    Ok(items)
}

const HEAD: &str = "SELECT e.body FROM knowledge_heads h
         JOIN knowledge_entries e ON e.id=h.entry
         WHERE h.key=? AND h.revision<=?
         ORDER BY h.revision DESC LIMIT 1";

pub(super) fn head(db: &Connection, key: &str, view: u64) -> Result<Option<Value>> {
    one(db, HEAD, params![key, view])
}

pub(super) fn leaves(db: &Connection, id: &str, view: u64) -> Result<Vec<Value>> {
    let root: String = db
        .query_row(
            "SELECT root FROM knowledge_entries WHERE id=? AND revision<=?",
            params![id, view],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(unavailable)?;
    many(db, include_str!("history/leaves.sql"), params![root, view])
}

impl Store {
    fn history<T>(&self, view: u64, read: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.read(|db| {
            check_view(db, view)?;
            read(db)
        })
    }

    pub fn head(&self, key: &str, view: u64) -> Result<Option<Value>> {
        self.history(view, |db| head(db, key, view))
    }

    /// visit active capability entries in one snapshot. false means a read
    /// budget or the consumer stopped the scan before exhausting the keys.
    pub fn visit_capabilities(
        &self,
        view: u64,
        mut visit: impl FnMut(Value) -> bool,
    ) -> Result<bool> {
        self.history(view, |db| {
            // seek past each key's entire history, including retired methods.
            let mut next =
                db.prepare("SELECT key FROM knowledge_heads WHERE key>? ORDER BY key LIMIT 1")?;
            let mut latest = db.prepare(HEAD)?;
            let mut key = String::new();
            let mut bytes = 0;
            let mut remaining = 2048;
            loop {
                let Some(name) = next
                    .query_row([&key], |r| r.get::<_, String>(0))
                    .optional()?
                else {
                    return Ok(true);
                };
                if remaining == 0 {
                    return Ok(false);
                }
                remaining -= 1;
                key = name;
                let Some(body) = latest
                    .query_row(params![key, view], |r| r.get::<_, String>(0))
                    .optional()?
                else {
                    continue;
                };
                bytes += body.len();
                if bytes > 4 * 1024 * 1024 {
                    return Ok(false);
                }
                let entry: Value = serde_json::from_str(&body)?;
                if entry["body"]["action"] == "register" && !visit(entry) {
                    return Ok(false);
                }
            }
        })
    }

    pub fn leaves(&self, id: &str, view: u64) -> Result<Vec<Value>> {
        self.history(view, |db| leaves(db, id, view))
    }

    pub fn launch(&self, run: &Reference, view: u64) -> Result<Option<Value>> {
        self.project.check_reference(run)?;
        self.history(view, |db| {
            let mut launches = many(
                db,
                include_str!("history/launch.sql"),
                params![run.id, view],
            )?;
            if launches.len() > 1 {
                return Err(Error::Conflict(
                    "multiple launches require an explicit request".into(),
                ));
            }
            let Some(mut item) = launches.pop() else {
                return Ok(None);
            };
            item["request"] = json!({
                "kind":"request", "caller":item["caller"], "id":item["id"], "view":view
            });
            Ok(Some(item))
        })
    }

    pub fn snapshots(&self, run: &Reference, view: u64) -> Result<Vec<Value>> {
        self.project.check_reference(run)?;
        self.history(view, |db| {
            many(
                db,
                "SELECT e.body FROM knowledge_edges l JOIN knowledge_entries e ON l.entry=e.id
                 WHERE l.kind='run' AND l.id=?1 AND e.kind='snapshot' AND e.revision<=?2
                 GROUP BY e.id ORDER BY e.revision,e.slot",
                params![run.id, view],
            )
        })
    }

    pub fn corrections(&self, record: &Value, view: u64) -> Result<Vec<Value>> {
        self.authorize(record)?;
        self.read(|db| {
            resolve(db, record)?;
            check_view(db, view)?;
            many(
                db,
                "SELECT e.body FROM knowledge_edges l JOIN knowledge_entries e ON l.entry=e.id
                 WHERE l.kind='record' AND l.role='corrects_record' AND l.run=?
                   AND l.source=? AND l.id=? AND e.revision<=?
                 ORDER BY e.revision,e.slot",
                params![
                    string(record, "run")?,
                    string(record, "source")?,
                    string(record, "id")?,
                    view
                ],
            )
        })
    }

    pub fn corrected_records(&self, run: &str, source: &str, view: u64) -> Result<Vec<String>> {
        self.history(view, |db| {
            const LIMIT: usize = 256;
            let mut stmt = db.prepare(
                "SELECT DISTINCT l.id FROM knowledge_edges l JOIN knowledge_entries e ON e.id=l.entry
                 WHERE l.kind='record' AND l.role='corrects_record' AND l.run=?
                   AND l.source=? AND e.revision<=? LIMIT ?",
            )?;
            let ids = stmt.query_map(params![run, source, view, LIMIT+1], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if ids.len() > LIMIT {
                return Err(Error::Limit("correction set".into()));
            }
            Ok(ids)
        })
    }
}
