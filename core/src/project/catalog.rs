//! investigations, runs and targets share the caller's project revision.
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;

use super::{
    Error, Project, Reference, Result, TargetRef, bump_revision, encode_bounded, validate_id,
};

impl Project {
    pub fn create_investigation(&self, id: &str, name: &str, metadata: Value) -> Result<Reference> {
        validate_id(id)?;
        validate_name(name)?;
        let body = encode_bounded(&metadata)?;
        self.transaction(|transaction| {
            let existing: Option<(String, String)> = transaction
                .query_row(
                    "SELECT name,metadata FROM investigations WHERE id=?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((stored_name, stored_body)) = existing {
                if stored_name != name || stored_body != body {
                    return Err(Error::Conflict(format!("investigation {id}")));
                }
            } else {
                insert_investigation(transaction, id, name, &body, bump_revision(transaction)?)?;
            }
            Ok(self.reference(id))
        })
    }

    pub fn create_run(
        &self,
        investigation: &Reference,
        id: &str,
        conditions: Value,
    ) -> Result<Reference> {
        self.check_reference(investigation)?;
        validate_id(id)?;
        let body = encode_bounded(&conditions)?;
        self.transaction(|transaction| {
            require_investigation(transaction, &investigation.id)?;
            let existing: Option<(String, String)> = transaction
                .query_row(
                    "SELECT investigation,conditions FROM runs WHERE id=?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((parent, stored_body)) = existing {
                if parent != investigation.id || stored_body != body {
                    return Err(Error::Conflict(format!("run {id}")));
                }
            } else {
                insert_run(
                    transaction,
                    id,
                    &investigation.id,
                    &body,
                    None,
                    bump_revision(transaction)?,
                )?;
            }
            Ok(self.reference(id))
        })
    }

    pub fn register_target(
        &self,
        run: &Reference,
        id: &str,
        identity: Value,
        owned: bool,
    ) -> Result<TargetRef> {
        self.check_reference(run)?;
        validate_id(id)?;
        let body = encode_bounded(&identity)?;
        self.transaction(|transaction| {
            require_run(transaction, &run.id)?;
            let existing: Option<(String, bool)> = transaction
                .query_row(
                    "SELECT identity,owned FROM targets WHERE run=?1 AND id=?2",
                    params![run.id, id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((stored, was_owned)) = existing {
                if stored != body || was_owned != owned {
                    return Err(Error::Conflict(format!("target {id}")));
                }
            } else {
                ensure_run_active(transaction, &run.id)?;
                let revision = bump_revision(transaction)?;
                transaction.execute(
                    "INSERT INTO targets(run,id,identity,owned,created_revision) VALUES (?1,?2,?3,?4,?5)",
                    params![run.id, id, body, owned, revision],
                )?;
            }
            Ok(TargetRef { project: self.id().to_owned(), run: run.id.clone(), id: id.to_owned() })
        })
    }

    pub fn run_conditions(&self, run: &Reference) -> Result<Value> {
        self.check_reference(run)?;
        self.with_connection(|connection| {
            let body: String = connection
                .query_row(
                    "SELECT conditions FROM runs WHERE id=?1",
                    [&run.id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| Error::NotFound(format!("run {}", run.id)))?;
            Ok(serde_json::from_str(&body)?)
        })
    }
}

pub(crate) fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 4096 {
        return Err(Error::Invalid(
            "investigation name must contain 1..=4096 bytes".into(),
        ));
    }
    Ok(())
}

pub(crate) fn allocate_investigation(
    tx: &Transaction<'_>,
    name: &str,
    metadata: &Value,
    revision: u64,
) -> Result<String> {
    let body = encode_bounded(metadata)?;
    let id = available_id(tx, INVESTIGATION)?;
    insert_investigation(tx, &id, name, &body, revision)?;
    Ok(id)
}

pub(crate) fn allocate_run(
    tx: &Transaction<'_>,
    investigation: &str,
    conditions: &Value,
    label: Option<&str>,
    revision: u64,
) -> Result<String> {
    let id = available_id(tx, RUN)?;
    insert_run(
        tx,
        &id,
        investigation,
        &encode_bounded(conditions)?,
        label,
        revision,
    )?;
    Ok(id)
}

fn available_id(tx: &Transaction<'_>, lookup: &str) -> Result<String> {
    let mut query = tx.prepare(lookup)?;
    loop {
        let id = Project::new_id()?;
        if !query.exists([&id])? {
            return Ok(id);
        }
    }
}

fn insert_investigation(
    tx: &Transaction<'_>,
    id: &str,
    name: &str,
    metadata: &str,
    revision: u64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO investigations(id,name,metadata,created_revision) VALUES (?1,?2,?3,?4)",
        params![id, name, metadata, revision],
    )?;
    Ok(())
}

fn insert_run(
    tx: &Transaction<'_>,
    id: &str,
    investigation: &str,
    conditions: &str,
    label: Option<&str>,
    revision: u64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO runs(id,investigation,conditions,created_revision,created_at_ms,label)
         VALUES (?1,?2,?3,?4,CAST(unixepoch('subsec')*1000 AS INTEGER),?5)",
        params![id, investigation, conditions, revision, label],
    )?;
    Ok(())
}

const RUN: &str = "SELECT 1 FROM runs WHERE id=?1";
const INVESTIGATION: &str = "SELECT 1 FROM investigations WHERE id=?1";

pub(crate) fn require_run(db: &Connection, id: &str) -> Result<()> {
    if !db.prepare(RUN)?.exists([id])? {
        return Err(Error::NotFound(format!("runs/{id}")));
    }
    Ok(())
}

pub(crate) fn require_investigation(db: &Connection, id: &str) -> Result<()> {
    if !db.prepare(INVESTIGATION)?.exists([id])? {
        return Err(Error::NotFound(format!("investigations/{id}")));
    }
    Ok(())
}

pub(crate) fn ensure_run_active(connection: &Connection, run: &str) -> Result<()> {
    require_run(connection, run)?;
    let terminal: Option<Option<String>> = connection
        .query_row(
            "SELECT terminal FROM control_scopes WHERE run_id=?1",
            [run],
            |row| row.get(0),
        )
        .optional()?;
    if terminal.flatten().is_some() {
        return Err(Error::Conflict(
            "run is terminal; new work needs a new run".into(),
        ));
    }
    Ok(())
}

impl Project {
    /// resolve a display abbreviation within one kind and project. exact ids
    /// win even when another record has the same prefix.
    pub fn resolve_id(&self, kind: &str, prefix: &str) -> Result<String> {
        let sql = match kind {
            "run" => "SELECT id FROM runs WHERE substr(id,1,length(?1))=?1 ORDER BY id LIMIT 2",
            "investigation" => {
                "SELECT id FROM investigations WHERE substr(id,1,length(?1))=?1 ORDER BY id LIMIT 2"
            }
            _ => return Err(Error::Invalid("unknown catalog kind".into())),
        };
        validate_id(prefix)?;
        self.with_connection(|connection| {
            let mut query = connection.prepare(sql)?;
            let ids = query
                .query_map([prefix], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            match ids.as_slice() {
                [] => Err(Error::NotFound(format!("{kind} {prefix}"))),
                [id, ..] if ids.len() == 1 || id == prefix => Ok(id.clone()),
                _ => Err(Error::Invalid(format!(
                    "ambiguous {kind} id, supply a longer prefix"
                ))),
            }
        })
    }
}

#[cfg(test)]
mod prefix_tests {
    use super::*;

    #[test]
    fn prefixes_stay_within_the_requested_kind_and_must_be_unique() {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "demo").unwrap();
        let inv = p
            .create_investigation("abc", "demo", serde_json::json!({}))
            .unwrap();
        for id in ["abc12", "abc123", "def45"] {
            p.create_run(&inv, id, serde_json::json!({})).unwrap();
        }
        assert!(p.resolve_id("run", "abc").is_err());
        assert_eq!(p.resolve_id("run", "abc12").unwrap(), "abc12");
        assert_eq!(p.resolve_id("investigation", "ab").unwrap(), "abc");
        assert_eq!(p.resolve_id("run", "def").unwrap(), "def45");
        assert!(p.resolve_id("run", "%").is_err());
    }
}
