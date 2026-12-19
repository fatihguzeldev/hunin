use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::{SourceHandle, SourceStatus, coverage};
use crate::project::{self, Error, Result};

impl SourceStatus {
    pub(crate) fn read(
        db: &Connection,
        run: &str,
        source: &str,
        view: Option<u64>,
    ) -> Result<Self> {
        let (definition, cutoff, outcome, ready, gap_count, closed) = db
            .query_row(
                "SELECT definition, CASE WHEN cutoff<=?3 THEN cutoff END,
                    CASE WHEN cutoff<=?3 THEN outcome END,
                    EXISTS(SELECT 1 FROM source_events WHERE run=?1 AND source=?2
                        AND kind='ready' AND revision<=?3),
                    (SELECT count(*) FROM source_events WHERE run=?1 AND source=?2
                        AND kind='gap' AND revision<=?3),
                    closed AND cutoff<=?3
                 FROM sources WHERE run=?1 AND id=?2 AND created_revision<=?3",
                params![run, source, view.unwrap_or(i64::MAX as u64)],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<u64>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| {
                Error::NotFound(match view {
                    Some(view) => format!("source {source} at view {view}"),
                    None => format!("source {source}"),
                })
            })?;
        Ok(Self {
            definition: serde_json::from_str(&definition)?,
            ready,
            gap_count,
            cutoff,
            closed,
            outcome: outcome.as_deref().map(serde_json::from_str).transpose()?,
        })
    }
}

impl SourceHandle {
    pub fn status(&self) -> Result<SourceStatus> {
        self.project.recover_source_owner(&self.run, &self.id)?;
        self.project
            .with_connection(|db| SourceStatus::read(db, &self.run, &self.id, None))
    }

    pub fn ready(&self, metadata: Value) -> Result<u64> {
        self.event("ready", "ready", metadata)
    }

    pub fn report_gap(&self, id: &str, gap: Value) -> Result<u64> {
        project::validate_id(id)?;
        self.event("gap", id, gap)
    }

    pub(super) fn event(&self, kind: &str, id: &str, value: Value) -> Result<u64> {
        self.project.recover_source_owner(&self.run, &self.id)?;
        let body = project::encode_bounded(&value)?;
        self.project.transaction(|transaction| {
            let closed: bool = transaction.query_row(
                "SELECT closed FROM sources WHERE run=?1 AND id=?2",
                params![self.run, self.id],
                |row| row.get(0),
            )?;
            if closed {
                return Err(Error::Closed);
            }
            let existing: Option<(String, u64)> = transaction
                .query_row(
                    "SELECT body,revision FROM source_events
                 WHERE run=?1 AND source=?2 AND kind=?3 AND id=?4",
                    params![self.run, self.id, kind, id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((old, revision)) = existing {
                return if old == body {
                    Ok(revision)
                } else {
                    Err(Error::Conflict(format!("source event {id}")))
                };
            }
            project::ensure_run_active(transaction, &self.run)?;
            let revision = project::bump_revision(transaction)?;
            transaction.execute(
                "INSERT INTO source_events(run,source,kind,id,body,revision)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![self.run, self.id, kind, id, body, revision],
            )?;
            Ok(revision)
        })
    }

    pub fn close(&self, outcome: Value) -> Result<u64> {
        self.project.recover_source_owner(&self.run, &self.id)?;
        let body = project::encode_bounded(&outcome)?;
        self.project.transaction(|transaction| {
            let (closed, previous, cutoff): (bool, Option<String>, Option<u64>) = transaction
                .query_row(
                    "SELECT closed,outcome,cutoff FROM sources WHERE run=?1 AND id=?2",
                    params![self.run, self.id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
            if closed {
                return if previous.as_deref() == Some(&body) {
                    cutoff.ok_or_else(|| Error::Invalid("closed source lacks cutoff".into()))
                } else {
                    Err(Error::Conflict(
                        "source already closed with another outcome".into(),
                    ))
                };
            }
            if outcome.get("schemas").is_some() {
                coverage::validate_close(transaction, &self.run, &self.id, &outcome)?;
            }
            let revision = project::bump_revision(transaction)?;
            transaction.execute(
                "UPDATE sources SET closed=1,outcome=?3,cutoff=?4 WHERE run=?1 AND id=?2",
                params![self.run, self.id, body, revision],
            )?;
            Ok(revision)
        })
    }
}
