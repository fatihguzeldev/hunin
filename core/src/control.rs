mod owner;
mod submission;
pub(crate) use owner::{OwnerSession, migrate_owners, verify_stopped};
pub(crate) use submission::CALLER;
pub use submission::{Investigation, NewRun, RunIntent, RunRequest, Submission};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::project::{
    Error, Project, Reference, Result, bump_revision, encode_bounded, ensure_run_active,
    validate_id,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Launch,
    Attach,
    Stop,
    Cancel,
    Finalize,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Launch => "launch",
            Self::Attach => "attach",
            Self::Stop => "stop",
            Self::Cancel => "cancel",
            Self::Finalize => "finalize",
        }
    }
    fn terminal(self) -> bool {
        matches!(self, Self::Stop | Self::Cancel | Self::Finalize)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RequestId {
    pub project: String,
    pub caller: String,
    pub id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RequestOutcome {
    pub request: RequestId,
    pub run: Reference,
    pub action: String,
    pub arguments: Value,
    pub generation: i64,
    pub state: String,
    pub result: Option<Value>,
}

#[derive(Clone, Debug)]
pub struct AcceptedRequest {
    pub outcome: RequestOutcome,
    pub newly_accepted: bool,
}

#[derive(Clone, Debug)]
pub struct Controller {
    project: Project,
}

struct Admission<'a> {
    key: &'a RequestId,
    revision: u64,
    intent_hash: Option<&'a [u8]>,
}

impl Controller {
    pub fn new(project: Project) -> Self {
        Self { project }
    }

    fn check(&self, key: &RequestId) -> Result<()> {
        if key.project != self.project.id() {
            return Err(Error::ForeignProject);
        }
        validate_id(&key.caller)?;
        validate_id(&key.id)
    }

    // Request identities are retained for the lifetime of their project, including uncertain effects.
    pub fn accept(
        &self,
        key: &RequestId,
        run: &Reference,
        action: Action,
        arguments: Value,
    ) -> Result<AcceptedRequest> {
        self.check(key)?;
        if key.caller == submission::CALLER {
            return Err(Error::Invalid("use submit for sidecar requests".into()));
        }
        self.project.check_reference(run)?;
        self.project.check_run(run)?;
        let arguments = encode_bounded(&arguments)?;
        self.project.recover_interrupted()?;
        self.project.transaction(|tx| {
            if let Some(existing) = load(tx, key)? {
                let stored: String = tx.query_row(
                    "SELECT arguments FROM control_requests WHERE caller=?1 AND id=?2",
                    params![key.caller, key.id],
                    |row| row.get(0),
                )?;
                if stored != arguments || existing.run != *run || existing.action != action.name() {
                    return Err(Error::Conflict(
                        "request identity reused with different intent".into(),
                    ));
                }
                return Ok(AcceptedRequest {
                    outcome: existing,
                    newly_accepted: false,
                });
            }
            let admission = Admission {
                key,
                revision: bump_revision(tx)?,
                intent_hash: None,
            };
            self.accept_effect(tx, admission, run, action, &arguments)
        })
    }

    fn accept_effect(
        &self,
        tx: &Transaction<'_>,
        admission: Admission<'_>,
        run: &Reference,
        action: Action,
        arguments: &str,
    ) -> Result<AcceptedRequest> {
        let Admission {
            key,
            revision,
            intent_hash,
        } = admission;
        ensure_run_active(tx, &run.id)?;
        tx.execute(
            "INSERT INTO control_scopes(run_id,generation,terminal) VALUES (?1,1,NULL) ON CONFLICT DO NOTHING",
            [&run.id],
        )?;
        // Terminal controls fence the entire run. Keep managed attachments
        // exclusive and prevent legacy controls from bypassing a live worker.
        if (intent_hash.is_none() || action == Action::Launch)
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM control_requests WHERE run_id=?1
                 AND (action='attach' OR (?2 AND action='launch')) AND intent_hash IS NOT NULL)",
                params![run.id, action.terminal()],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(Error::Conflict(
                "use the run's managed capture owner".into(),
            ));
        }
        // Legacy callers can have multiple launches. Once a run uses the
        // single-launch contract, enforce it across both entry points.
        if action == Action::Launch {
            let conflict: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM control_requests WHERE run_id=?1
                 AND action='launch') AND (?2 OR EXISTS(
                 SELECT 1 FROM control_requests WHERE run_id=?1 AND intent_hash IS NOT NULL))",
                params![run.id, intent_hash.is_some()],
                |row| row.get(0),
            )?;
            if conflict {
                return Err(Error::Conflict("run already has a launch".into()));
            }
        }
        let mut generation: i64 = tx.query_row(
            "SELECT generation FROM control_scopes WHERE run_id=?1",
            [&run.id],
            |row| row.get(0),
        )?;
        if action.terminal() {
            generation = generation
                .checked_add(1)
                .ok_or_else(|| Error::Limit("control generation exhausted".into()))?;
            tx.execute(
                "UPDATE control_scopes SET generation=?3,terminal=?2 WHERE run_id=?1",
                params![run.id, format!("{}:accepted", action.name()), generation],
            )?;
            tx.execute(
                "UPDATE control_requests
                 SET result=CASE WHEN state='accepted' THEN ?2 ELSE ?3 END,
                     state=CASE WHEN state='accepted' THEN 'cancelled' ELSE 'uncertain' END
                 WHERE run_id=?1 AND state IN ('accepted','dispatched')",
                params![run.id,encode_bounded(&json!({"reason":"terminal control accepted before dispatch","cleanup_pending":false}))?,encode_bounded(&json!({"reason":"terminal control accepted after dispatch","cleanup_pending":true}))?],
            )?;
        }
        tx.execute(
            "INSERT INTO control_requests(caller,id,run_id,action,arguments,generation,state,created_revision,intent_hash)
             VALUES (?1,?2,?3,?4,?5,?6,'accepted',?7,?8)",
            params![key.caller,key.id,run.id,action.name(),arguments,generation,revision,intent_hash],
        )?;
        let slot = self.project.owner_slot(tx)?;
        tx.execute(
            "INSERT INTO control_owners(caller,id,slot) VALUES (?1,?2,?3)",
            params![key.caller, key.id, slot],
        )?;
        Ok(AcceptedRequest {
            outcome: load(tx, key)?.ok_or_else(|| Error::NotFound("accepted request".into()))?,
            newly_accepted: true,
        })
    }

    pub fn lookup(&self, key: &RequestId) -> Result<RequestOutcome> {
        self.check(key)?;
        self.project.recover_request_owner(key)?;
        self.project.with_connection(|connection| {
            load(connection, key)?.ok_or_else(|| Error::NotFound("control request".into()))
        })
    }

    /// Select the launch that supplied a run's measurements. A run with multiple
    /// launches has no single population or measurement interval.
    pub fn launch_for_run(&self, run: &Reference) -> Result<RequestOutcome> {
        self.project.check_reference(run)?;
        self.project.recover_interrupted()?;
        self.project.with_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT caller,id FROM control_requests WHERE run_id=?1 AND action='launch' LIMIT 2",
            )?;
            let mut rows = statement.query([&run.id])?;
            let row = rows.next()?.ok_or_else(|| Error::NotFound(format!("launch for run {}", run.id)))?;
            let key = RequestId { project: run.project.clone(), caller: row.get(0)?, id: row.get(1)? };
            if rows.next()?.is_some() {
                return Err(Error::Conflict(format!("multiple launches in run {}", run.id)));
            }
            load(connection, &key)?.ok_or_else(|| Error::NotFound("launch request".into()))
        })
    }

    fn check_execution_owner(&self, tx: &Transaction<'_>, key: &RequestId) -> Result<()> {
        let owner: Option<i64> = tx
            .query_row(
                "SELECT o.slot FROM control_requests r JOIN control_owners o USING(caller,id)
                 WHERE r.caller=?1 AND r.id=?2 AND r.intent_hash IS NOT NULL",
                params![key.caller, key.id],
                |row| row.get(0),
            )
            .optional()?;
        if owner.is_some() && self.project.active_owner_slot() != owner {
            return Err(Error::Conflict(
                "request belongs to a different execution owner".into(),
            ));
        }
        Ok(())
    }

    // This compare-and-set must commit before issuing the external effect, even on a retry.
    pub fn dispatch(&self, key: &RequestId) -> Result<RequestOutcome> {
        self.check(key)?;
        self.project.recover_request_owner(key)?;
        self.project.transaction(|tx| {
            let request =
                load(tx, key)?.ok_or_else(|| Error::NotFound("control request".into()))?;
            if request.state != "accepted" {
                return Err(Error::Conflict("only an accepted request can be dispatched".into()));
            }
            let generation: i64 = tx.query_row(
                "SELECT generation FROM control_scopes WHERE run_id=?1",
                [&request.run.id],
                |row| row.get(0),
            )?;
            if request.generation != generation {
                return Err(Error::Conflict(
                    "request cannot be dispatched again or after terminal control".into(),
                ));
            }
            self.check_execution_owner(tx, key)?;
            tx.execute(
                "UPDATE control_requests SET state='dispatched' WHERE caller=?1 AND id=?2",
                params![key.caller, key.id],
            )?;
            let slot = self.project.owner_slot(tx)?;
            tx.execute("INSERT INTO control_owners(caller,id,slot) VALUES (?1,?2,?3) ON CONFLICT(caller,id) DO UPDATE SET slot=excluded.slot",params![key.caller,key.id,slot])?;
            bump_revision(tx)?;
            load(tx, key)?.ok_or_else(|| Error::NotFound("dispatched request".into()))
        })
    }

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
            let request =
                load(tx, key)?.ok_or_else(|| Error::NotFound("control request".into()))?;
            let current: i64 = tx.query_row(
                "SELECT generation FROM control_scopes WHERE run_id=?1",
                [&request.run.id],
                |row| row.get(0),
            )?;
            if request.generation != generation {
                return Err(Error::Conflict("completion generation mismatch".into()));
            }
            if request.state == "succeeded" || request.state == "failed" {
                let expected = if succeeded { "succeeded" } else { "failed" };
                if request.state == expected && request.result.as_ref() == Some(&result) {
                    return Ok(request);
                }
                return Err(Error::Conflict("terminal completion changed".into()));
            }
            if !matches!(request.state.as_str(), "dispatched" | "uncertain") {
                return Err(Error::Conflict("request has no dispatched effect".into()));
            }
            self.check_execution_owner(tx, key)?;
            let stale = generation != current || request.state == "uncertain";
            let state = if stale {
                "uncertain"
            } else if succeeded {
                "succeeded"
            } else {
                "failed"
            };
            let body = if stale {
                let mut late = request.result.clone().unwrap_or_else(|| json!({}));
                late["late_completion"] = result.clone();
                late["cleanup_pending"] = json!(true);
                encode_bounded(&late)?
            } else {
                encoded.clone()
            };
            tx.execute(
                "UPDATE control_requests SET state=?3,result=?4 WHERE caller=?1 AND id=?2",
                params![key.caller, key.id, state, body],
            )?;
            if !stale && matches!(request.action.as_str(), "stop" | "cancel" | "finalize") {
                let terminal = if succeeded {
                    format!("{}:completed", request.action)
                } else {
                    format!("{}:failed", request.action)
                };
                tx.execute(
                    "UPDATE control_scopes SET terminal=?2 WHERE run_id=?1",
                    params![request.run.id, terminal],
                )?;
            }
            release_control_owner(tx, key)?;
            let revision = bump_revision(tx)?;
            if !stale {
                crate::knowledge::execution(tx, &self.project, &request, &result, revision)?;
            }
            load(tx, key)?.ok_or_else(|| Error::NotFound("completed request".into()))
        })
    }

    pub fn interrupted(&self, key: &RequestId) -> Result<RequestOutcome> {
        self.check(key)?;
        self.project.recover_request_owner(key)?;
        self.project.transaction(|tx| {
            let request = load(tx,key)?.ok_or_else(||Error::NotFound("control request".into()))?;
            if request.state == "dispatched" {
                self.check_execution_owner(tx, key)?;
                tx.execute("UPDATE control_requests SET state='uncertain',result=?3 WHERE caller=?1 AND id=?2",params![key.caller,key.id,encode_bounded(&json!({"reason":"effect result lost across interruption","cleanup_pending":true}))?])?;
                bump_revision(tx)?;
            }
            load(tx,key)?.ok_or_else(||Error::NotFound("interrupted request".into()))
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
            self.reconcile_in(tx, key, evidence, cleanup_complete)
        })
    }
    fn reconcile_in(
        &self,
        tx: &Transaction<'_>,
        key: &RequestId,
        evidence: Value,
        cleanup_complete: bool,
    ) -> Result<RequestOutcome> {
        let request = load(tx, key)?.ok_or_else(|| Error::NotFound("control request".into()))?;
        if request.state != "uncertain" {
            return Err(Error::Conflict(
                "only uncertain effects can be reconciled".into(),
            ));
        }
        self.check_execution_owner(tx, key)?;
        let mut result = request.result.unwrap_or_else(|| json!({}));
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
        let body = encode_bounded(&result)?;
        tx.execute(
            "UPDATE control_requests SET state=?3,result=?4 WHERE caller=?1 AND id=?2",
            params![
                key.caller,
                key.id,
                if cleanup_complete {
                    "reconciled"
                } else {
                    "uncertain"
                },
                body
            ],
        )?;
        release_control_owner(tx, key)?;

        load(tx, key)?.ok_or_else(|| Error::NotFound("reconciled request".into()))
    }

    pub fn run_state(&self, run: &Reference) -> Result<Value> {
        self.project.check_reference(run)?;
        self.project.check_run(run)?;
        self.project.recover_interrupted()?;
        self.project.with_connection(|connection| {
            let state: Option<(i64, Option<String>)> = connection
                .query_row(
                    "SELECT generation,terminal FROM control_scopes WHERE run_id=?1",
                    [&run.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let (generation, terminal) = state.unwrap_or((1, None));
            let interrupted:bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM control_requests WHERE run_id=?1 AND action IN ('launch','attach') AND json_extract(result,'$.interrupted')=1)",
                [&run.id], |row|row.get(0))?;
            Ok(json!({"generation":generation,"terminal":terminal,"has_interrupted_capture":interrupted}))
        })
    }
}

fn release_control_owner(tx: &rusqlite::Transaction<'_>, key: &RequestId) -> Result<()> {
    // A late reply or partial cleanup cannot transfer a live managed owner's authority.
    tx.execute(
        "DELETE FROM control_owners WHERE caller=?1 AND id=?2
         AND NOT EXISTS (
             SELECT 1 FROM control_requests WHERE caller=?1 AND id=?2
             AND intent_hash IS NOT NULL AND state='uncertain'
         )
         AND NOT EXISTS (
             SELECT 1 FROM owned_sources o JOIN sources s ON (s.run,s.id)=(o.run,o.source)
             WHERE o.caller=?1 AND o.request=?2 AND s.closed=0
         )",
        params![key.caller, key.id],
    )?;
    Ok(())
}

fn load(connection: &Connection, key: &RequestId) -> Result<Option<RequestOutcome>> {
    let row: Option<(String,String,String,i64,String,Option<String>)> = connection.query_row("SELECT run_id,action,arguments,generation,state,result FROM control_requests WHERE caller=?1 AND id=?2",params![key.caller,key.id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?))).optional()?;
    row.map(|(run, action, arguments, generation, state, result)| {
        Ok(RequestOutcome {
            request: key.clone(),
            run: Reference {
                project: key.project.clone(),
                id: run,
            },
            action,
            arguments: serde_json::from_str(&arguments)?,
            generation,
            state,
            result: result.map(|body| serde_json::from_str(&body)).transpose()?,
        })
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(root: &std::path::Path, project: &str) -> (Project, Controller, Reference, RequestId) {
        let p = Project::create(root, project).unwrap();
        let i = p
            .create_investigation("investigation", "preview", json!({}))
            .unwrap();
        let r = p.create_run(&i, "run", json!({"input":"assets"})).unwrap();
        let key = RequestId {
            project: project.into(),
            caller: "agent".into(),
            id: "launch-1".into(),
        };
        (p.clone(), Controller::new(p), r, key)
    }

    #[test]
    fn request_intent_survives_lost_result_without_repeating_effect() {
        let root = tempfile::tempdir().unwrap();
        let (p, c, run, key) = setup(root.path(), "a");
        let accepted = c
            .accept(&key, &run, Action::Launch, json!({"program":"preview"}))
            .unwrap();
        assert!(accepted.newly_accepted);
        let dispatch = c.dispatch(&key).unwrap();
        drop(c);
        drop(p);
        let c = Controller::new(Project::open(root.path(), "a").unwrap());
        assert!(
            !c.accept(&key, &run, Action::Launch, json!({"program":"preview"}))
                .unwrap()
                .newly_accepted
        );
        assert!(c.dispatch(&key).is_err());
        assert_eq!(c.interrupted(&key).unwrap().state, "uncertain");
        assert!(
            c.accept(&key, &run, Action::Launch, json!({"program":"other"}))
                .is_err()
        );
        let late = c
            .complete(&key, dispatch.generation, true, json!({"pid":123}))
            .unwrap();
        assert_eq!(late.state, "uncertain");
        assert!(late.result.unwrap()["cleanup_pending"].as_bool().unwrap());
    }

    #[test]
    fn terminal_control_fences_late_launch_and_novel_registration() {
        let root = tempfile::tempdir().unwrap();
        let (p, c, run, key) = setup(root.path(), "a");
        c.accept(&key, &run, Action::Launch, json!({})).unwrap();
        let dispatch = c.dispatch(&key).unwrap();
        let cancel = RequestId {
            id: "cancel-1".into(),
            ..key.clone()
        };
        c.accept(&cancel, &run, Action::Cancel, json!({})).unwrap();
        assert_eq!(
            c.complete(&key, dispatch.generation, true, json!({"pid":42}))
                .unwrap()
                .state,
            "uncertain"
        );
        assert!(
            p.register_target(&run, "late", json!({"pid":42}), true)
                .is_err()
        );
        assert!(c.dispatch(&key).is_err());
        assert!(c.dispatch(&cancel).is_ok());
    }

    #[test]
    fn equal_request_ids_remain_project_bound() {
        let root = tempfile::tempdir().unwrap();
        let (_, a, ra, ka) = setup(root.path(), "a");
        let (_, b, rb, kb) = setup(root.path(), "b");
        a.accept(&ka, &ra, Action::Launch, json!({"a":1})).unwrap();
        b.accept(&kb, &rb, Action::Launch, json!({"b":2})).unwrap();
        assert!(b.lookup(&ka).is_err());
        assert!(a.accept(&ka, &rb, Action::Launch, json!({})).is_err());
        assert_eq!(b.lookup(&kb).unwrap().run.project, "b");
    }
}
