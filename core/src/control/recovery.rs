//! Only a released OS lease authorizes recovery. Close open sources and
//! checkpoint every affected request in the same writer transaction.
use std::path::Path;

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

use super::{RequestId, owner::lock_slot};
use crate::project::{Error, Project, Result, bump_revision, encode_bounded, revision};

impl Project {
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
        let slot = self.with_connection(|db| {
            Ok(db
                .query_row(
                    "SELECT c.slot FROM owned_sources o
                 JOIN control_owners c ON (c.caller,c.id)=(o.caller,o.request)
                 WHERE o.run=?1 AND o.source=?2 AND c.slot!=?3",
                    params![run, source, own],
                    |row| row.get(0),
                )
                .optional()?)
        })?;
        self.recover_slots(slot.as_slice())
    }

    fn recover_slots(&self, slots: &[i64]) -> Result<()> {
        if slots.is_empty() {
            return Ok(());
        }
        // Serialize the liveness decision with dispatch and other recoveries. A
        // simultaneous opener must not mistake another recoverer's lock for a live owner.
        self.transaction(|tx| {
            let previous_view = revision(tx)?;
            for &slot in slots {
                if let Some(_lock) = lock_slot(self.directory(), slot)? {
                    recover_slot(tx, self.directory(), slot, previous_view)?;
                }
            }
            Ok(())
        })
    }
}

fn recover_slot(
    tx: &Transaction<'_>,
    directory: &Path,
    slot: i64,
    previous_view: u64,
) -> Result<()> {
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
        tx.execute(
            "UPDATE sources SET closed=1,cutoff=?3,outcome=?4
             WHERE closed=0 AND (run,id) IN (
                 SELECT run,source FROM owned_sources WHERE caller=?1 AND request=?2
             )",
            params![caller, id, revision, details],
        )?;
        if matches!(state.as_str(), "accepted" | "dispatched" | "uncertain") {
            let outcome = if dispatched { "uncertain" } else { "cancelled" };
            let details = match row.get::<_, Option<String>>(7)? {
                Some(prior) => recovery_result(interruption, &prior, previous_view)?,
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
