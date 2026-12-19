//! request-first run creation. only the handle that wins acceptance may dispatch.
use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    AcceptedRequest, Action, Admission, Controller, RequestId, RequestOutcome, request::Replay,
};
use crate::project::{
    Error, Project, ProjectBinding, Reference, Result, allocate_investigation, allocate_run,
    bump_revision, encode_bounded, require_investigation, validate_id, validate_name,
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
    /// no request or run has been written. retain this exact request before submitting it.
    Prepared(RunRequest),
    /// only a newly accepted effect needs dispatch. create-only requests are already complete.
    Accepted(AcceptedRequest),
}

impl Controller {
    /// submit a retained identity against this controller's selected project.
    pub fn submit_known(&self, id: &str, intent: RunIntent) -> Result<AcceptedRequest> {
        let request = RunRequest {
            project: self.project.binding(),
            request_id: Some(id.to_owned()),
            intent,
        };
        match self.submit(request)? {
            Submission::Accepted(accepted) => Ok(accepted),
            Submission::Prepared(_) => unreachable!("request id supplied"),
        }
    }

    pub fn request_key(&self, id: &str) -> Result<RequestId> {
        if !super::is_sidecar_request_id(id) {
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

    /// inspect a sidecar request on this store without recovering its owner.
    /// only the owner can accept controls or advance the recorded generation.
    pub fn recorded_request(&self, id: &str) -> Result<RequestOutcome> {
        let key = self.request_key(id)?;
        self.project.with_connection(|db| {
            self.project.check_store(db)?;
            key.require(db)
        })
    }

    /// resolve a sidecar request against the selected store without any run id.
    /// on reconnect, use Project::open_bound with the original store binding first.
    pub fn lookup_request(&self, id: &str) -> Result<RequestOutcome> {
        self.project.check_binding(&self.project.binding())?;
        self.lookup(&self.request_key(id)?)
    }

    /// submit the original intent. include all workload inputs, resolved defaults and
    /// output checks in the arguments. the host verifies access before calling core.
    /// a retry must not depend on re-resolving defaults or re-opening workload files.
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
        if let Some(prior) = key.replay(tx, Replay::Submitted(digest))? {
            return Ok(prior);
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
                    "INSERT INTO control_requests(
                        caller,id,run_id,action,arguments,generation,state,created_revision,intent_hash
                     ) VALUES (?1,?2,?3,'create_run','{}',1,'succeeded',?4,?5)",
                    params![key.caller, key.id, created.id, revision, digest],
                )?;
                key.accepted(tx)
            }
            RunIntent::Capture { run, arguments } => {
                let created = self.allocate_run(tx, run, revision)?;
                self.accept_launch(tx, admission, &created, arguments)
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
                self.require_attachment(tx, &run.id, attachment)?;
                let action = if *cancel {
                    Action::Cancel
                } else {
                    Action::Stop
                };
                self.accept_effect(tx, admission, run, action, &encode_bounded(attachment)?)
            }
            RunIntent::Launch { run, arguments } => {
                self.project.check_reference(run)?;
                self.accept_launch(tx, admission, run, arguments)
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
                let review = super::completion::Review {
                    generation: *generation,
                    view: *view,
                    revision,
                };
                self.reconcile_in(
                    tx,
                    request,
                    evidence.clone(),
                    *cleanup_complete,
                    Some(review),
                )?;
                tx.execute(
                    include_str!("reconcile.sql"),
                    params![
                        key.caller,
                        key.id,
                        encode_bounded(intent)?,
                        generation,
                        revision,
                        digest,
                        request.caller,
                        request.id
                    ],
                )?;
                key.accepted(tx)
            }
            RunIntent::Cancel { run, launch } => {
                self.project.check_reference(run)?;
                self.require_cancel_target(tx, run, launch)?;
                self.accept_effect(tx, admission, run, Action::Cancel, &encode_bounded(launch)?)
            }
        }
    }

    fn accept_launch(
        &self,
        tx: &Transaction<'_>,
        admission: Admission<'_>,
        run: &Reference,
        arguments: &Value,
    ) -> Result<AcceptedRequest> {
        crate::knowledge::preparation(tx, &self.project, run, arguments, admission.revision)?;
        self.accept_effect(
            tx,
            admission,
            run,
            Action::Launch,
            &encode_bounded(arguments)?,
        )
    }

    fn require_cancel_target(
        &self,
        tx: &Transaction<'_>,
        run: &Reference,
        launch: &RequestId,
    ) -> Result<()> {
        self.check(launch)?;
        let target = launch.require(tx)?;
        if target.run != *run || target.action != "launch" {
            return Err(Error::Conflict("expected a launch for this run".into()));
        }
        if !matches!(target.state.as_str(), "accepted" | "dispatched") {
            return Err(Error::Conflict(
                "launch no longer active, inspect its recorded outcome".into(),
            ));
        }
        self.check_execution_owner(tx, launch)?;
        // terminal control fences the whole run. never cancel a sibling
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
        Ok(())
    }

    fn allocate_run(&self, tx: &Transaction<'_>, run: &NewRun, revision: u64) -> Result<Reference> {
        if let Some(label) = &run.label {
            validate_id(label)?;
        }
        let investigation = match &run.investigation {
            Investigation::Existing(reference) => {
                self.project.check_reference(reference)?;
                require_investigation(tx, &reference.id)?;
                reference.id.clone()
            }
            Investigation::New { name, metadata } => {
                validate_name(name)?;
                allocate_investigation(tx, name, metadata, revision)?
            }
        };
        let id = allocate_run(
            tx,
            &investigation,
            &run.conditions,
            run.label.as_deref(),
            revision,
        )?;
        Ok(self.project.reference(id))
    }
}
