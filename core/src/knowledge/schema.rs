use crate::project::{Result, bump_revision};
use rusqlite::Transaction;

pub(crate) fn migrate(tx: &Transaction<'_>, legacy: bool) -> Result<()> {
    tx.execute_batch(include_str!("schema.sql"))?;
    tx.execute_batch(super::retrieval::SCHEMA)?;
    let revision = if legacy {
        tx.execute(
            "INSERT INTO changed_requests SELECT caller,id FROM control_requests",
            [],
        )?;
        bump_revision(tx)?
    } else {
        0
    };
    tx.execute("INSERT INTO knowledge_meta VALUES(?1)", [revision])?;
    checkpoint(tx)
}

// control may update several requests before assigning a revision. publish
// only the final state visible to a reader of the committed transaction.
pub(crate) fn checkpoint(tx: &Transaction<'_>) -> Result<()> {
    if !tx.query_row("SELECT EXISTS(SELECT 1 FROM changed_requests)", [], |r| {
        r.get::<_, bool>(0)
    })? {
        return Ok(());
    }
    tx.execute_batch(include_str!("checkpoint.sql"))?;
    Ok(())
}
