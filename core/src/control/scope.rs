//! Each terminal control fences the whole run in the admission transaction.
use super::Action;
use crate::project::{Error, Result, encode_bounded, ensure_run_active};
use rusqlite::{Transaction, params};
use serde_json::json;

pub(super) fn generation(tx: &Transaction<'_>, run: &str) -> Result<i64> {
    Ok(tx.query_row(
        "SELECT generation FROM control_scopes WHERE run_id=?1",
        [run],
        |row| row.get(0),
    )?)
}

pub(super) fn admit(tx: &Transaction<'_>, run: &str, action: Action, managed: bool) -> Result<i64> {
    ensure_run_active(tx, run)?;
    tx.execute(
        "INSERT INTO control_scopes(run_id,generation,terminal) VALUES (?1,1,NULL) ON CONFLICT DO NOTHING",
        [run],
    )?;
    // Terminal controls fence the entire run. Keep managed attachments
    // exclusive and prevent legacy controls from bypassing a live worker.
    if (!managed || action == Action::Launch)
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_requests WHERE run_id=?1
             AND (action='attach' OR (?2 AND action='launch')) AND intent_hash IS NOT NULL)",
            params![run, action.terminal()],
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
            params![run, managed],
            |row| row.get(0),
        )?;
        if conflict {
            return Err(Error::Conflict("run already has a launch".into()));
        }
    }

    let current = generation(tx, run)?;
    if !action.terminal() {
        return Ok(current);
    }
    let next = current
        .checked_add(1)
        .ok_or_else(|| Error::Limit("control generation exhausted".into()))?;
    tx.execute(
        "UPDATE control_scopes SET generation=?3,terminal=?2 WHERE run_id=?1",
        params![run, format!("{}:accepted", action.name()), next],
    )?;
    let cancelled = encode_bounded(&json!({
        "reason": "terminal control accepted before dispatch",
        "cleanup_pending": false
    }))?;
    let uncertain = encode_bounded(&json!({
        "reason": "terminal control accepted after dispatch",
        "cleanup_pending": true
    }))?;
    tx.execute(
        "UPDATE control_requests
         SET result=CASE WHEN state='accepted' THEN ?2 ELSE ?3 END,
             state=CASE WHEN state='accepted' THEN 'cancelled' ELSE 'uncertain' END
         WHERE run_id=?1 AND state IN ('accepted','dispatched')",
        params![run, cancelled, uncertain],
    )?;
    Ok(next)
}

pub(super) fn finish_terminal(
    tx: &Transaction<'_>,
    run: &str,
    generation: i64,
    action: &str,
    outcome: &str,
) -> Result<()> {
    if matches!(action, "stop" | "cancel" | "finalize") {
        tx.execute(
            "UPDATE control_scopes SET terminal=?3 WHERE run_id=?1 AND generation=?2",
            params![run, generation, format!("{action}:{outcome}")],
        )?;
    }
    Ok(())
}
