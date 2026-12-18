use super::RequestId;
use crate::lease::FileLease;
use crate::project::{Error, Project, Result, bump_revision};
use rusqlite::{OptionalExtension, Transaction, params};
use std::{
    fs::{File, TryLockError},
    path::Path,
    sync::OnceLock,
};

// each independently opened project handle owns its dispatched work. the os releases
// the lock on process exit, including a crash. slot files are reused, never unlinked.
#[derive(Default)]
pub(crate) struct OwnerSession(OnceLock<OwnerSlot>);

#[derive(Debug)]
struct OwnerSlot {
    number: i64,
    _lease: FileLease,
}

pub(super) fn lock_slot(directory: &Path, slot: i64) -> Result<Option<FileLease>> {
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
    // called under the connection's immediate transaction. a slot carrying
    // durable ownership cannot be reused until recovery commits.
    fn owner_slot(&self, tx: &Transaction<'_>) -> Result<i64> {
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

    pub(super) fn claim_control(&self, tx: &Transaction<'_>, key: &RequestId) -> Result<()> {
        let slot = self.owner_slot(tx)?;
        tx.execute(
            "INSERT INTO control_owners(caller,id,slot) VALUES (?1,?2,?3)
             ON CONFLICT(caller,id) DO UPDATE SET slot=excluded.slot",
            params![key.caller, key.id, slot],
        )?;
        Ok(())
    }

    pub(super) fn active_owner_slot(&self) -> Option<i64> {
        self.owner_session().0.get().map(|slot| slot.number)
    }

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

pub(super) fn release_control_owner(tx: &Transaction<'_>, key: &RequestId) -> Result<()> {
    // a late reply or partial cleanup cannot transfer a live managed owner's authority.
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

impl super::Controller {
    pub(super) fn require_attachment(
        &self,
        tx: &Transaction<'_>,
        run: &str,
        attachment: &RequestId,
    ) -> Result<()> {
        self.check(attachment)?;
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_requests r JOIN control_owners o USING(caller,id)
             WHERE r.run_id=?1 AND r.caller=?2 AND r.id=?3 AND o.slot=?4
             AND r.action='attach' AND r.state='dispatched' AND r.intent_hash IS NOT NULL)",
            params![
                run,
                attachment.caller,
                attachment.id,
                self.project.active_owner_slot()
            ],
            |row| row.get(0),
        )?;
        if !active {
            return Err(Error::Conflict(
                "expected a live attachment owned by this session".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn check_execution_owner(
        &self,
        tx: &Transaction<'_>,
        key: &RequestId,
    ) -> Result<()> {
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

    /// record an empty capture directory before preparation can put producer
    /// output there. recovery retains the locator even if a child outlives its owner.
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
            let slot = self
                .project
                .active_owner_slot()
                .ok_or_else(|| Error::Conflict("capture has no execution owner".into()))?;
            let bound = tx.execute(
                "UPDATE control_owners SET scratch=?4
                 WHERE caller=?1 AND id=?2 AND slot=?3 AND scratch IS NULL
                   AND EXISTS (
                       SELECT 1 FROM control_requests
                       WHERE caller=?1 AND id=?2 AND action='launch' AND state='dispatched'
                   )",
                params![request.caller, request.id, slot, name],
            )?;
            if bound != 1 {
                return Err(Error::Conflict(
                    "capture scratch requires a fresh owned dispatch".into(),
                ));
            }
            Ok(())
        })
    }
}

pub(crate) fn migrate_owners(tx: &Transaction<'_>, upgrading: bool) -> Result<()> {
    tx.execute_batch(SCHEMA)?;
    if upgrading {
        // an older writer may still be alive. its database carries no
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
    // a concurrent fork holds another reference to the same open file description until exec.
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

// the immediate migration transaction excludes new admissions. an existing
// worker can still be outside sqlite operating on its target.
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
