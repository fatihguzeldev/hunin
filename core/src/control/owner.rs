use super::RequestId;
use crate::lease::FileLease;
use crate::project::{Error, Project, Result, bump_revision, encode_bounded};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::{
    fs::{File, TryLockError},
    path::Path,
    sync::OnceLock,
};

// Each independently opened project handle owns its dispatched work. The OS releases
// the lock on process exit, including a crash. Slot files are reused, never unlinked.
#[derive(Default)]
pub(crate) struct OwnerSession(OnceLock<OwnerSlot>);

#[derive(Debug)]
struct OwnerSlot {
    number: i64,
    _lease: FileLease,
}

fn lock_slot(directory: &Path, slot: i64) -> Result<Option<FileLease>> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join(format!("control-owner-{slot}.lock")))?;
    match FileLease::exclusive(file) {
        Ok(lease) => Ok(Some(lease)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

impl Project {
    // Called under the connection's immediate transaction. A slot carrying
    // durable ownership cannot be reused until recovery commits.
    pub(crate) fn owner_slot(&self, tx: &Transaction<'_>) -> Result<i64> {
        let session = &self.owner_session().0;
        if let Some(slot) = session.get() {
            return Ok(slot.number);
        }
        for slot in 0..i64::MAX {
            let used = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM control_owners WHERE slot=?1)",
                [slot],
                |row| row.get::<_, bool>(0),
            )?;
            if !used && let Some(lock) = lock_slot(self.directory(), slot)? {
                session
                    .set(OwnerSlot {
                        number: slot,
                        _lease: lock,
                    })
                    .expect("project writer serialized");
                return Ok(slot);
            }
        }
        Err(Error::Limit("no available control owner slot".into()))
    }

    pub(super) fn active_owner_slot(&self) -> Option<i64> {
        self.owner_session().0.get().map(|slot| slot.number)
    }

    /// A fresh open and status reads both detect interrupted owners. Other project
    /// handles in the same process use independent open file descriptions.
    pub(crate) fn recover_interrupted(&self) -> Result<()> {
        let own = self.active_owner_slot().unwrap_or(-1);
        let slots = self.with_connection(|db| {
            let mut statement =
                db.prepare("SELECT DISTINCT slot FROM control_owners WHERE slot!=?1")?;
            Ok(statement
                .query_map([own], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?)
        })?;
        self.recover_slots(&slots)
    }

    pub(super) fn recover_request_owner(&self, key: &RequestId) -> Result<()> {
        let own = self.active_owner_slot().unwrap_or(-1);
        let slot = self.with_connection(|db| {
            Ok(db
                .query_row(
                    "SELECT slot FROM control_owners WHERE caller=?1 AND id=?2 AND slot!=?3",
                    params![key.caller, key.id, own],
                    |row| row.get(0),
                )
                .optional()?)
        })?;
        self.recover_slots(slot.as_slice())
    }

    pub(crate) fn recover_source_owner(&self, run: &str, source: &str) -> Result<()> {
        let own = self.active_owner_slot().unwrap_or(-1);
        let slot = self.with_connection(|db| Ok(db.query_row(
            "SELECT c.slot FROM owned_sources o JOIN control_owners c ON (c.caller,c.id)=(o.caller,o.request) WHERE o.run=?1 AND o.source=?2 AND c.slot!=?3",
            params![run,source,own], |row| row.get(0)).optional()?))?;
        self.recover_slots(slot.as_slice())
    }

    fn recover_slots(&self, slots: &[i64]) -> Result<()> {
        if slots.is_empty() {
            return Ok(());
        }
        // Serialize the liveness decision with dispatch and other recoveries. A
        // simultaneous opener must not mistake another recoverer's lock for a live owner.
        self.transaction(|tx| {
            for &slot in slots {
                if let Some(_lock) = lock_slot(self.directory(), slot)? {
                    recover_slot(tx, self.directory(), slot)?;
                }
            }
            Ok(())
        })
    }
}

fn recover_slot(tx: &Transaction<'_>, directory: &Path, slot: i64) -> Result<()> {
    let mut rows = tx.prepare(
        "SELECT o.caller,o.id,o.scratch,r.run_id,r.action,r.generation,r.state,
                CASE WHEN r.state='uncertain' THEN r.result END
         FROM control_owners o JOIN control_requests r USING(caller,id) WHERE o.slot=?1",
    )?;
    let mut entries = rows.query([slot])?;
    while let Some(row) = entries.next()? {
        let caller: String = row.get(0)?;
        let id: String = row.get(1)?;
        let scratch: Option<String> = row.get(2)?;
        let run: String = row.get(3)?;
        let action: String = row.get(4)?;
        let generation: i64 = row.get(5)?;
        let state: String = row.get(6)?;
        let dispatched = state != "accepted" && state != "cancelled";
        let temporary_area = scratch.map(|name| directory.join("tmp").join(name));
        let interruption = json!({
            "interrupted": true, "complete": false, "collection_complete": false,
            "reason": "execution owner ended before completion",
            "application_outcome": "unknown", "cleanup_pending": dispatched,
            "temporary_area": temporary_area,
            "durability_boundary": "previously committed structured records only"
        });
        let details = encode_bounded(&interruption)?;
        let revision = bump_revision(tx)?;
        tx.execute("UPDATE sources SET closed=1,cutoff=?3,outcome=?4 WHERE closed=0 AND (run,id) IN (SELECT run,source FROM owned_sources WHERE caller=?1 AND request=?2)",
            params![caller,id,revision,details])?;
        if matches!(state.as_str(), "accepted" | "dispatched" | "uncertain") {
            let outcome = if dispatched { "uncertain" } else { "cancelled" };
            let details = match row.get::<_, Option<String>>(7)? {
                Some(prior) => recovery_result(interruption, &prior, revision - 1)?,
                None => details,
            };
            tx.execute(
                "UPDATE control_requests SET state=?3,result=?4 WHERE caller=?1 AND id=?2",
                params![caller, id, outcome, details],
            )?;
            if matches!(action.as_str(), "stop" | "cancel" | "finalize") {
                tx.execute(
                    "UPDATE control_scopes SET terminal=?3 WHERE run_id=?1 AND generation=?2",
                    params![run, generation, format!("{action}:interrupted")],
                )?;
            }
        }
    }
    tx.execute("DELETE FROM control_owners WHERE slot=?1", [slot])?;
    Ok(())
}

fn recovery_result(mut interruption: Value, prior: &str, view: u64) -> Result<String> {
    let mut previous: Value = serde_json::from_str(prior)?;
    for key in ["late_completion", "reconciliation"] {
        if let Some(value) = previous.get_mut(key) {
            interruption[key] = value.take();
        }
    }
    // A near-limit reply must never prevent reopening the store. Its complete
    // contents are still available in the request history at the previous view.
    match encode_bounded(&interruption) {
        Err(Error::Limit(_)) => {
            let fields = interruption.as_object_mut().unwrap();
            fields.remove("late_completion");
            fields.remove("reconciliation");
            interruption["previous_result_view"] = json!(view);
            encode_bounded(&interruption)
        }
        result => result,
    }
}

impl Project {
    pub(crate) fn require_capture_owner(
        &self,
        tx: &Transaction<'_>,
        request: &RequestId,
        run: &str,
        existing_source: Option<&str>,
    ) -> Result<()> {
        let slot = self
            .active_owner_slot()
            .ok_or_else(|| Error::Conflict("source requires an execution owner".into()))?;
        let owned: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM control_owners o JOIN control_requests r USING(caller,id)
                WHERE r.run_id=?1 AND r.caller=?2 AND r.id=?3 AND o.slot=?4
                  AND r.action IN ('launch','attach') AND r.state='dispatched'
            )",
            params![run, request.caller, request.id, slot],
            |row| row.get(0),
        )?;
        if !owned {
            return Err(Error::Conflict(
                "source requires a dispatched capture owned by this session".into(),
            ));
        }
        if let Some(source) = existing_source {
            let same: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM owned_sources
                               WHERE run=?1 AND source=?2 AND caller=?3 AND request=?4)",
                params![run, source, request.caller, request.id],
                |row| row.get(0),
            )?;
            if !same {
                return Err(Error::Conflict(
                    "source already belongs to another producer".into(),
                ));
            }
        }
        Ok(())
    }
}

impl RequestId {
    pub(crate) fn bind_source(&self, tx: &Transaction<'_>, run: &str, source: &str) -> Result<()> {
        tx.execute(
            "INSERT INTO owned_sources(run,source,caller,request) VALUES (?1,?2,?3,?4)",
            params![run, source, self.caller, self.id],
        )?;
        Ok(())
    }
}

impl super::Controller {
    /// Record an empty capture directory before preparation can put producer
    /// output there. Recovery retains the locator even if a child outlives its owner.
    pub fn bind_capture_directory(&self, request: &RequestId, path: &Path) -> Result<()> {
        self.check(request)?;
        if path.parent() != Some(self.project.directory().join("tmp").as_path()) {
            return Err(Error::Invalid(
                "capture directory must belong to the project".into(),
            ));
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::Invalid("invalid capture directory name".into()))?;
        self.project.transaction(|tx| {
            let slot = self.project.active_owner_slot().ok_or_else(|| Error::Conflict("capture has no execution owner".into()))?;
            if tx.execute("UPDATE control_owners SET scratch=?4 WHERE caller=?1 AND id=?2 AND slot=?3 AND scratch IS NULL AND EXISTS(SELECT 1 FROM control_requests r WHERE r.caller=?1 AND r.id=?2 AND r.action='launch' AND r.state='dispatched')", params![request.caller,request.id,slot,name])? != 1 {
                return Err(Error::Conflict("capture scratch requires a fresh owned dispatch".into()));
            }
            Ok(())
        })
    }
}

pub(crate) fn migrate_owners(tx: &Transaction<'_>, upgrading: bool) -> Result<()> {
    tx.execute_batch(SCHEMA)?;
    if upgrading {
        // An older writer may still be alive. Its database carries no
        // ownership witness that would justify closing a request or source.
        let changed = tx.execute(
            "UPDATE control_requests
                SET result=json_object('owner_liveness','unknown','reason','this request predates execution-owner tracking')
              WHERE state IN ('accepted','dispatched') AND result IS NULL",
            [],
        )?;
        if changed > 0 {
            bump_revision(tx)?;
        }
    }
    Ok(())
}

const SCHEMA: &str = "
CREATE INDEX IF NOT EXISTS control_requests_by_run ON control_requests(run_id,action);
CREATE TABLE IF NOT EXISTS control_owners(caller TEXT NOT NULL,id TEXT NOT NULL,slot INTEGER NOT NULL CHECK(slot>=0),scratch TEXT,PRIMARY KEY(caller,id),FOREIGN KEY(caller,id) REFERENCES control_requests(caller,id)) STRICT;
CREATE INDEX IF NOT EXISTS control_owner_slot ON control_owners(slot);
CREATE TABLE IF NOT EXISTS owned_sources(run TEXT NOT NULL,source TEXT NOT NULL,caller TEXT NOT NULL,request TEXT NOT NULL,PRIMARY KEY(run,source),FOREIGN KEY(run,source) REFERENCES sources(run,id),FOREIGN KEY(caller,request) REFERENCES control_owners(caller,id) ON DELETE CASCADE) STRICT;
CREATE INDEX IF NOT EXISTS owned_source_request ON owned_sources(caller,request);
";

#[cfg(unix)]
#[test]
fn a_duplicate_descriptor_does_not_extend_capture_ownership() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::create(root.path(), "p").unwrap();
    let slot = project.transaction(|tx| project.owner_slot(tx)).unwrap();
    let dir = project.directory().to_owned();
    // A concurrent fork holds another reference to the same open file description until exec.
    let duplicate = project
        .owner_session()
        .0
        .get()
        .unwrap()
        ._lease
        .duplicate_descriptor();
    let live = project.clone();
    drop(project);
    assert!(lock_slot(&dir, slot).unwrap().is_none());
    drop(live);
    assert!(lock_slot(&dir, slot).unwrap().is_some());
    drop(duplicate);
}

// The immediate migration transaction excludes new admissions. An existing
// worker can still be outside SQLite operating on its target.
pub(crate) fn verify_stopped(tx: &Transaction<'_>, directory: &Path) -> Result<()> {
    let mut slots = tx.prepare("SELECT DISTINCT slot FROM control_owners")?;
    for slot in slots.query_map([], |r| r.get(0))? {
        if lock_slot(directory, slot?)?.is_none() {
            return Err(Error::Conflict(
                "stop execution owners before migration".into(),
            ));
        }
    }
    Ok(())
}
