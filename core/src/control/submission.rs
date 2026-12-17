//! Request-first run creation. Only the handle that wins acceptance may dispatch.
use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{AcceptedRequest, Action, Admission, Controller, RequestId, RequestOutcome, load};
use crate::project::{
    Error, Project, ProjectBinding, Reference, Result, bump_revision, encode_bounded,
    insert_investigation, insert_run, require_id, validate_id, validate_name,
};

pub(crate) const CALLER: &str = "hunin-sidecar-v1";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    pub project: ProjectBinding,
    pub request_id: Option<String>,
    pub intent: RunIntent,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum RunIntent {
    Create {
        run: NewRun,
    },
    Capture {
        run: NewRun,
        arguments: Value,
    },
    Attach {
        run: NewRun,
        arguments: Value,
    },
    Detach {
        run: Reference,
        attachment: RequestId,
        cancel: bool,
    },
    Launch {
        run: Reference,
        arguments: Value,
    },
    Cancel {
        run: Reference,
        launch: RequestId,
    },
    Reconcile {
        request: RequestId,
        generation: i64,
        view: u64,
        evidence: Value,
        cleanup_complete: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRun {
    pub investigation: Investigation,
    pub label: Option<String>,
    pub conditions: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Investigation {
    Existing(Reference),
    New { name: String, metadata: Value },
}

#[derive(Clone, Debug)]
pub enum Submission {
    /// No request or run has been written. Retain this exact request before submitting it.
    Prepared(RunRequest),
    /// Only a newly accepted effect needs dispatch. Create-only requests are already complete.
    Accepted(AcceptedRequest),
}

impl Controller {
    fn request_key(&self, id: &str) -> Result<RequestId> {
        if id.len() != 32
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return Err(Error::Invalid(
                "request id requires 32 lowercase hexadecimal digits".into(),
            ));
        }
        Ok(RequestId {
            project: self.project.id().into(),
            caller: CALLER.into(),
            id: id.into(),
        })
    }

    /// Resolve a sidecar request against the selected store without any run id.
    /// On reconnect, use Project::open_bound with the original store binding first.
    pub fn lookup_request(&self, id: &str) -> Result<RequestOutcome> {
        self.project.check_binding(&self.project.binding())?;
        self.lookup(&self.request_key(id)?)
    }

    /// Submit the original intent. Include all workload inputs, resolved defaults and
    /// output checks in the arguments. The host verifies access before calling core.
    /// A retry must not depend on re-resolving defaults or re-opening workload files.
    pub fn submit(&self, mut request: RunRequest) -> Result<Submission> {
        self.project.check_binding(&request.project)?;
        let digest = Sha256::digest(encode_bounded(&("run-intent-v1", &request.intent))?);
        let Some(id) = &request.request_id else {
            request.request_id = Some(Project::new_id()?);
            return Ok(Submission::Prepared(request));
        };
        let key = self.request_key(id)?;
        self.project.recover_interrupted()?;
        self.project
            .transaction(|tx| self.accept_intent(tx, &key, &request.intent, &digest))
            .map(Submission::Accepted)
    }

    fn accept_intent(
        &self,
        tx: &Transaction<'_>,
        key: &RequestId,
        intent: &RunIntent,
        digest: &[u8],
    ) -> Result<AcceptedRequest> {
        if let Some(outcome) = load(tx, key)? {
            let matches: bool = tx.query_row(
                "SELECT intent_hash IS ?3 FROM control_requests WHERE caller=?1 AND id=?2",
                params![key.caller, key.id, digest],
                |row| row.get(0),
            )?;
            if !matches {
                return Err(Error::Conflict(
                    "request identity reused with different intent".into(),
                ));
            }
            return Ok(AcceptedRequest {
                outcome,
                newly_accepted: false,
            });
        }

        crate::knowledge::guard_key(tx, &key.id)?;
        let revision = bump_revision(tx)?;
        let admission = Admission {
            key,
            revision,
            intent_hash: Some(digest),
        };
        match intent {
            RunIntent::Create { run } => {
                let created = self.allocate_run(tx, run, revision)?;

                tx.execute(
                        "INSERT INTO control_requests(caller,id,run_id,action,arguments,generation,state,created_revision,intent_hash)
                         VALUES (?1,?2,?3,'create_run','{}',1,'succeeded',?4,?5)",
                        params![key.caller,key.id,created.id,revision,digest],
                    )?;
                Ok(AcceptedRequest {
                    outcome: load(tx, key)?.ok_or_else(|| Error::NotFound("created run".into()))?,
                    newly_accepted: true,
                })
            }
            RunIntent::Capture { run, arguments } => {
                let created = self.allocate_run(tx, run, revision)?;
                crate::knowledge::preparation(tx, &self.project, &created, arguments, revision)?;
                self.accept_effect(
                    tx,
                    admission,
                    &created,
                    Action::Launch,
                    &encode_bounded(arguments)?,
                )
            }
            RunIntent::Attach { run, arguments } => {
                let created = self.allocate_run(tx, run, revision)?;
                self.accept_effect(
                    tx,
                    admission,
                    &created,
                    Action::Attach,
                    &encode_bounded(arguments)?,
                )
            }
            RunIntent::Detach {
                run,
                attachment,
                cancel,
            } => {
                self.project.check_reference(run)?;
                self.check(attachment)?;
                let active: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM control_requests r JOIN control_owners o USING(caller,id)
                     WHERE r.run_id=?1 AND r.caller=?2 AND r.id=?3 AND o.slot=?4
                     AND r.action='attach' AND r.state='dispatched' AND r.intent_hash IS NOT NULL)",
                    params![run.id, attachment.caller, attachment.id, self.project.active_owner_slot()],
                    |row| row.get(0),
                )?;
                if !active {
                    return Err(Error::Conflict(
                        "expected a live attachment owned by this session".into(),
                    ));
                }
                let action = if *cancel {
                    Action::Cancel
                } else {
                    Action::Stop
                };
                self.accept_effect(tx, admission, run, action, &encode_bounded(attachment)?)
            }
            RunIntent::Launch { run, arguments } => {
                self.project.check_reference(run)?;
                crate::knowledge::preparation(tx, &self.project, run, arguments, revision)?;
                self.accept_effect(
                    tx,
                    admission,
                    run,
                    Action::Launch,
                    &encode_bounded(arguments)?,
                )
            }
            RunIntent::Reconcile {
                request,
                generation,
                view,
                evidence,
                cleanup_complete,
            } => {
                self.check(request)?;
                if !evidence.as_object().is_some_and(|m| !m.is_empty()) {
                    return Err(Error::Invalid("reconciliation requires evidence".into()));
                }
                let target = load(tx, request)?.ok_or_else(|| Error::NotFound("request".into()))?;
                let (current,last):(i64,u64)=tx.query_row("SELECT generation,(SELECT max(revision) FROM knowledge_controls WHERE caller=?1 AND id=?2) FROM control_scopes WHERE run_id=?3",params![request.caller,request.id,target.run.id],|r|Ok((r.get(0)?,r.get(1)?)))?;
                if current != *generation || *view < last || *view >= revision {
                    return Err(Error::Conflict("stale reconciliation".into()));
                }
                let resolved =
                    Self::reconcile_in(tx, request, evidence.clone(), *cleanup_complete)?;
                tx.execute("INSERT INTO control_requests(caller,id,run_id,action,arguments,generation,state,result,created_revision,intent_hash)
                 VALUES(?1,?2,?3,'reconcile',?4,?5,'succeeded',?6,?7,?8)",params![key.caller,key.id,target.run.id,encode_bounded(intent)?,generation,encode_bounded(&resolved.result)?,revision,digest])?;
                Ok(AcceptedRequest {
                    outcome: load(tx, key)?
                        .ok_or_else(|| Error::NotFound("reconciliation".into()))?,
                    newly_accepted: true,
                })
            }
            RunIntent::Cancel { run, launch } => {
                self.project.check_reference(run)?;
                self.check(launch)?;
                let target = load(tx, launch)?.ok_or_else(|| Error::NotFound("launch".into()))?;
                if target.run != *run || target.action != "launch" {
                    return Err(Error::Conflict("expected a launch for this run".into()));
                }
                if !matches!(target.state.as_str(), "accepted" | "dispatched") {
                    return Err(Error::Conflict(
                        "launch no longer active, inspect its recorded outcome".into(),
                    ));
                }
                self.check_execution_owner(tx, launch)?;
                // Terminal control fences the whole run. Never cancel a sibling
                // launch or a concurrent attachment by naming only one launch.
                let ambiguous: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM control_requests WHERE run_id=?1
                         AND (action='launch' OR state IN ('accepted','dispatched'))
                         AND (caller,id) != (?2,?3))",
                    params![run.id, launch.caller, launch.id],
                    |row| row.get(0),
                )?;
                if ambiguous {
                    return Err(Error::Conflict("ambiguous cancellation scope".into()));
                }
                self.accept_effect(tx, admission, run, Action::Cancel, &encode_bounded(launch)?)
            }
        }
    }

    fn allocate_run(&self, tx: &Transaction<'_>, run: &NewRun, revision: u64) -> Result<Reference> {
        if let Some(label) = &run.label {
            validate_id(label)?;
        }
        let investigation = match &run.investigation {
            Investigation::Existing(reference) => {
                self.project.check_reference(reference)?;
                require_id(tx, "investigations", &reference.id)?;
                reference.id.clone()
            }
            Investigation::New { name, metadata } => {
                validate_name(name)?;
                let id = available_id(tx, "investigations")?;
                insert_investigation(tx, &id, name, &encode_bounded(metadata)?, revision)?;
                id
            }
        };
        let id = available_id(tx, "runs")?;
        insert_run(
            tx,
            &id,
            &investigation,
            &encode_bounded(&run.conditions)?,
            run.label.as_deref(),
            revision,
        )?;
        Ok(self.project.reference(&id))
    }
}

fn available_id(tx: &Transaction<'_>, table: &str) -> Result<String> {
    loop {
        let id = Project::new_id()?;
        match require_id(tx, table, &id) {
            Err(Error::NotFound(_)) => return Ok(id),
            Ok(()) => continue,
            Err(error) => return Err(error),
        }
    }
}
