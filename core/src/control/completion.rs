//! Publish effect results, interruption evidence and cleanup under the original request.
use rusqlite::{Transaction, params};
use serde_json::{Value, json};

use super::{Controller, RequestId, RequestOutcome, owner, scope};
use crate::project::{Error, Result, bump_revision, encode_bounded};

pub(super) struct Review {
    pub generation: i64,
    pub view: u64,
    pub revision: u64,
}

fn update_result(tx: &Transaction<'_>, key: &RequestId, state: &str, body: &str) -> Result<()> {
    tx.execute(
        "UPDATE control_requests SET state=?3,result=?4 WHERE caller=?1 AND id=?2",
        params![key.caller, key.id, state, body],
    )?;
    Ok(())
}

fn prior_details(request: RequestOutcome) -> Result<Value> {
    match request.result {
        None => Ok(json!({})),
        Some(value @ Value::Object(_)) => Ok(value),
        _ => Err(Error::Invalid("invalid interruption details".into())),
    }
}

impl Controller {
    pub fn complete(
        &self,
        key: &RequestId,
        generation: i64,
        succeeded: bool,
        result: Value,
    ) -> Result<RequestOutcome> {
        self.check(key)?;
        self.project.recover_request_owner(key)?;
        let encoded = encode_bounded(&result)?;
        self.project.transaction(|tx| {
            let request = key.require(tx)?;
            if request.generation != generation {
                return Err(Error::Conflict("completion generation mismatch".into()));
            }
            let expected = if succeeded { "succeeded" } else { "failed" };
            if matches!(request.state.as_str(), "succeeded" | "failed") {
                if request.state == expected && request.result.as_ref() == Some(&result) {
                    return Ok(request);
                }
                return Err(Error::Conflict("terminal completion changed".into()));
            }
            if !matches!(request.state.as_str(), "dispatched" | "uncertain") {
                return Err(Error::Conflict("request has no dispatched effect".into()));
            }
            self.check_execution_owner(tx, key)?;
            let revision = bump_revision(tx)?;
            if request.state == "uncertain" || generation != scope::generation(tx, &request.run.id)?
            {
                let mut late = prior_details(request)?;
                late["late_completion"] = result;
                late["cleanup_pending"] = json!(true);
                update_result(tx, key, "uncertain", &encode_bounded(&late)?)?;
            } else {
                update_result(tx, key, expected, &encoded)?;
                scope::finish_terminal(
                    tx,
                    &request.run.id,
                    generation,
                    &request.action,
                    if succeeded { "completed" } else { "failed" },
                )?;
                crate::knowledge::execution(tx, &self.project, &request, &result, revision)?;
            }
            owner::release_control_owner(tx, key)?;
            key.require(tx)
        })
    }

    pub fn interrupted(&self, key: &RequestId) -> Result<RequestOutcome> {
        self.check(key)?;
        self.project.recover_request_owner(key)?;
        self.project.transaction(|tx| {
            let request = key.require(tx)?;
            if request.state != "dispatched" {
                return Ok(request);
            }
            self.check_execution_owner(tx, key)?;
            let body = encode_bounded(&json!({
                "reason": "effect result lost across interruption",
                "cleanup_pending": true
            }))?;
            update_result(tx, key, "uncertain", &body)?;
            bump_revision(tx)?;
            key.require(tx)
        })
    }

    pub fn reconcile(
        &self,
        key: &RequestId,
        evidence: Value,
        cleanup_complete: bool,
    ) -> Result<RequestOutcome> {
        self.check(key)?;
        self.project.recover_request_owner(key)?;
        self.project.transaction(|tx| {
            bump_revision(tx)?;
            self.reconcile_in(tx, key, evidence, cleanup_complete, None)?;
            key.require(tx)
        })
    }

    pub(super) fn reconcile_in(
        &self,
        tx: &Transaction<'_>,
        key: &RequestId,
        evidence: Value,
        cleanup_complete: bool,
        review: Option<Review>,
    ) -> Result<()> {
        let request = key.require(tx)?;
        if request.state != "uncertain" {
            return Err(Error::Conflict(
                "only uncertain effects can be reconciled".into(),
            ));
        }
        if let Some(review) = review {
            let current = scope::generation(tx, &request.run.id)?;
            let last: u64 = tx.query_row(
                "SELECT max(revision) FROM knowledge_controls WHERE caller=?1 AND id=?2",
                params![key.caller, key.id],
                |row| row.get(0),
            )?;
            if current != review.generation || review.view < last || review.view >= review.revision
            {
                return Err(Error::Conflict("stale reconciliation".into()));
            }
        }
        self.check_execution_owner(tx, key)?;
        let mut result = prior_details(request)?;
        // A worker can attest cleanup with its own late report. Keep one
        // copy of that payload within the structured result budget.
        if result["interrupted"] != true && result.get("late_completion") == Some(&evidence) {
            result.as_object_mut().unwrap().remove("late_completion");
        }
        result["reconciliation"] = evidence;
        result["cleanup_pending"] = json!(!cleanup_complete);
        if cleanup_complete && result.get("temporary_area").is_some() {
            result["temporary_area"] = Value::Null;
        }
        let state = if cleanup_complete {
            "reconciled"
        } else {
            "uncertain"
        };
        update_result(tx, key, state, &encode_bounded(&result)?)?;
        owner::release_control_owner(tx, key)
    }
}
