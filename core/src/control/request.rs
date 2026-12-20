//! read the outcome and the identity used to admit it from the same row.
use rusqlite::{Connection, Row, Transaction, params, types::ValueRef};
use serde_json::{Value, json};

use super::{AcceptedRequest, Controller, RequestId, RequestOutcome};
use crate::project::{Error, Reference, Result};

impl RequestId {
    fn read(&self, db: &Connection, expected: Option<&[u8]>) -> Result<Option<RequestOutcome>> {
        let mut stmt = db.prepare(
            "SELECT run_id,action,arguments,generation,state,result,intent_hash
             FROM control_requests WHERE caller=?1 AND id=?2",
        )?;
        let mut rows = stmt.query(params![self.caller, self.id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        if let Some(digest) = expected
            && row.get_ref("intent_hash")? != ValueRef::Blob(digest)
        {
            return Err(Error::Conflict(
                "request identity reused with different intent".into(),
            ));
        }
        self.outcome(row).map(Some)
    }

    fn outcome(&self, row: &Row<'_>) -> Result<RequestOutcome> {
        let arguments: String = row.get("arguments")?;
        let result: Option<String> = row.get("result")?;
        Ok(RequestOutcome {
            request: self.clone(),
            run: Reference {
                project: self.project.clone(),
                id: row.get("run_id")?,
            },
            action: row.get("action")?,
            arguments: serde_json::from_str(&arguments)?,
            generation: row.get("generation")?,
            state: row.get("state")?,
            result: result.as_deref().map(serde_json::from_str).transpose()?,
        })
    }

    pub(super) fn require(&self, db: &Connection) -> Result<RequestOutcome> {
        self.read(db, None)?
            .ok_or_else(|| Error::NotFound("control request".into()))
    }

    pub(super) fn replay(
        &self,
        tx: &Transaction<'_>,
        expected: &[u8],
    ) -> Result<Option<AcceptedRequest>> {
        Ok(self
            .read(tx, Some(expected))?
            .map(|outcome| AcceptedRequest {
                outcome,
                newly_accepted: false,
            }))
    }

    pub(super) fn accepted(&self, tx: &Transaction<'_>) -> Result<AcceptedRequest> {
        Ok(AcceptedRequest {
            outcome: self.require(tx)?,
            newly_accepted: true,
        })
    }
}

impl Controller {
    /// at most two matches suffice to distinguish a unique abbreviation.
    pub fn request_ids(&self, prefix: &str) -> Result<Vec<String>> {
        if prefix.is_empty() || prefix.len() > 32 || !prefix.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::Invalid(
                "expected a request id or its unique prefix".into(),
            ));
        }
        self.project.with_connection(|db| {
            self.project.check_store(db)?;
            let mut statement =
                db.prepare("SELECT id FROM control_requests WHERE caller=? AND id GLOB ? LIMIT 2")?;
            Ok(statement
                .query_map(params![super::CALLER, format!("{prefix}*")], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// verify intent and outcome from the same row without changing ownership.
    pub fn matching_submission(
        &self,
        id: &str,
        digest: &[u8; 32],
    ) -> Result<Option<RequestOutcome>> {
        let key = self.request_key(id)?;
        self.project.with_connection(|db| {
            self.project.check_store(db)?;
            key.read(db, Some(digest))
        })
    }

    pub fn lookup(&self, key: &RequestId) -> Result<RequestOutcome> {
        self.check(key)?;
        self.project.recover_request_owner(key)?;
        self.project.with_connection(|db| key.require(db))
    }

    pub fn launch_for_run(&self, run: &Reference) -> Result<RequestOutcome> {
        self.project.check_reference(run)?;
        self.project.recover_interrupted()?;
        self.project.with_connection(|db| {
            let mut stmt = db.prepare(
                "SELECT caller,id,run_id,action,arguments,generation,state,result
                 FROM control_requests WHERE run_id=?1 AND action='launch'",
            )?;
            let mut rows = stmt.query([&run.id])?;
            let row = rows
                .next()?
                .ok_or_else(|| Error::NotFound(format!("launch for run {}", run.id)))?;
            let key = RequestId {
                project: run.project.clone(),
                caller: row.get("caller")?,
                id: row.get("id")?,
            };
            key.outcome(row)
        })
    }

    pub fn run_state(&self, run: &Reference) -> Result<Value> {
        self.project.check_run(run)?;
        self.project.recover_interrupted()?;
        self.project.with_connection(|db| {
            let state = db.query_row(include_str!("run_scope.sql"), [&run.id], |row| {
                Ok(json!({
                    "generation": row.get::<_,i64>(0)?,
                    "terminal": row.get::<_,Option<String>>(1)?,
                    "has_interrupted_capture": row.get::<_,bool>(2)?,
                }))
            })?;
            Ok(state)
        })
    }
}
