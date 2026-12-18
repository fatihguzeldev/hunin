mod completion;
mod owner;
mod recovery;
mod request;
mod scope;
mod submission;
pub(crate) use owner::{OwnerSession, migrate_owners, verify_stopped};
pub(crate) use submission::CALLER;
pub use submission::{Investigation, NewRun, RunIntent, RunRequest, Submission};

use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::project::{
    Error, Project, Reference, Result, bump_revision, encode_bounded, validate_id,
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

/// managed runs and knowledge receipts share the sidecar request namespace.
/// explicit callers can still supply their own project-local identifiers.
pub fn is_sidecar_request_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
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

    // request identities are retained for the lifetime of their project, including uncertain effects.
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
        self.project.check_run(run)?;
        let arguments = encode_bounded(&arguments)?;
        self.project.recover_interrupted()?;
        self.project.transaction(|tx| {
            let expected = request::Replay::Explicit {
                run,
                action,
                arguments: &arguments,
            };
            if let Some(prior) = key.replay(tx, expected)? {
                return Ok(prior);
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
        let generation = scope::admit(tx, &run.id, action, intent_hash.is_some())?;
        tx.execute(
            "INSERT INTO control_requests(
                 caller,id,run_id,action,arguments,generation,state,created_revision,intent_hash
             ) VALUES (?1,?2,?3,?4,?5,?6,'accepted',?7,?8)",
            params![
                key.caller,
                key.id,
                run.id,
                action.name(),
                arguments,
                generation,
                revision,
                intent_hash
            ],
        )?;
        self.project.claim_control(tx, key)?;
        key.accepted(tx)
    }

    // this compare-and-set must commit before issuing the external effect, even on a retry.
    pub fn dispatch(&self, key: &RequestId) -> Result<RequestOutcome> {
        self.check(key)?;
        self.project.recover_request_owner(key)?;
        self.project.transaction(|tx| {
            let mut request = key.require(tx)?;
            if request.state != "accepted" {
                return Err(Error::Conflict(
                    "only an accepted request can be dispatched".into(),
                ));
            }
            if request.generation != scope::generation(tx, &request.run.id)? {
                return Err(Error::Conflict(
                    "request cannot be dispatched again or after terminal control".into(),
                ));
            }
            self.check_execution_owner(tx, key)?;
            tx.execute(
                "UPDATE control_requests SET state='dispatched' WHERE caller=?1 AND id=?2",
                params![key.caller, key.id],
            )?;
            self.project.claim_control(tx, key)?;
            bump_revision(tx)?;
            request.state = "dispatched".into();
            Ok(request)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
