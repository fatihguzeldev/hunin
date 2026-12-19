//! each terminal control fences the whole run in the admission transaction.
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

pub(super) fn admit(tx: &Transaction<'_>, run: &str, action: Action) -> Result<i64> {
    ensure_run_active(tx, run)?;
    tx.execute(
        "INSERT INTO control_scopes(run_id,generation,terminal) VALUES (?1,1,NULL) ON CONFLICT DO NOTHING",
        [run],
    )?;
    // a capture is unique for the lifetime of the run. only targeted cancel
    // or detach may fence it while an effect or cleanup is outstanding.
    if matches!(action, Action::Launch | Action::Attach | Action::Finalize)
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_requests r
             LEFT JOIN control_owners o USING(caller,id)
             WHERE r.run_id=?1 AND r.action IN ('launch','attach')
             AND (NOT ?2 OR o.slot IS NOT NULL
                  OR r.state IN ('accepted','dispatched','uncertain')))",
            params![run, action == Action::Finalize],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Err(Error::Conflict("run already has a capture".into()));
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
