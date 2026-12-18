//! Read the outcome and the identity used to admit it from the same row.
use rusqlite::{Connection, Row, Transaction, params, types::ValueRef};
use serde_json::{Value, json};

use super::{AcceptedRequest, Action, Controller, RequestId, RequestOutcome};
use crate::project::{Error, Reference, Result};

pub(super) enum Replay<'a> {
    Explicit {
        run: &'a Reference,
        action: Action,
        arguments: &'a str,
    },
    Submitted(&'a [u8]),
}

impl RequestId {
    fn read(
        &self,
        db: &Connection,
        expected: Option<Replay<'_>>,
    ) -> Result<Option<RequestOutcome>> {
        let mut stmt = db.prepare(
            "SELECT run_id,action,arguments,generation,state,result,intent_hash
             FROM control_requests WHERE caller=?1 AND id=?2",
        )?;
        let mut rows = stmt.query(params![self.caller, self.id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let matches = match expected {
            None => true,
            Some(Replay::Submitted(hash)) => row.get_ref("intent_hash")? == ValueRef::Blob(hash),
            Some(Replay::Explicit {
                run,
                action,
                arguments,
            }) => {
                row.get::<_, String>("run_id")? == run.id
                    && row.get::<_, String>("action")? == action.name()
                    && row.get_ref("arguments")? == ValueRef::Text(arguments.as_bytes())
            }
        };
        if !matches {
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
        expected: Replay<'_>,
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
    pub fn lookup(&self, key: &RequestId) -> Result<RequestOutcome> {
        self.check(key)?;
        self.project.recover_request_owner(key)?;
        self.project.with_connection(|db| key.require(db))
    }

    /// Multiple launches have no single measurement population or interval.
    pub fn launch_for_run(&self, run: &Reference) -> Result<RequestOutcome> {
        self.project.check_reference(run)?;
        self.project.recover_interrupted()?;
        self.project.with_connection(|db| {
            let mut stmt = db.prepare(
                "SELECT caller,id,run_id,action,arguments,generation,state,result
                 FROM control_requests WHERE run_id=?1 AND action='launch' LIMIT 2",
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
            let launch = key.outcome(row)?;
            if rows.next()?.is_some() {
                return Err(Error::Conflict(format!(
                    "multiple launches in run {}",
                    run.id
                )));
            }
            Ok(launch)
        })
    }

    pub fn run_state(&self, run: &Reference) -> Result<Value> {
        self.project.check_run(run)?;
        self.project.recover_interrupted()?;
        self.project.with_connection(|db| {
            let state = db.query_row(
                "SELECT coalesce(scope.generation,1), scope.terminal, EXISTS(
                     SELECT 1 FROM control_requests
                     WHERE run_id=?1 AND action IN ('launch','attach')
                       AND json_extract(result,'$.interrupted')=1
                 )
                 FROM runs LEFT JOIN control_scopes scope ON scope.run_id=runs.id
                 WHERE runs.id=?1",
                [&run.id],
                |row| {
                    Ok(json!({
                        "generation": row.get::<_,i64>(0)?,
                        "terminal": row.get::<_,Option<String>>(1)?,
                        "has_interrupted_capture": row.get::<_,bool>(2)?,
                    }))
                },
            )?;
            Ok(state)
        })
    }
}
