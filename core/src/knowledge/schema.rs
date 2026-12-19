use crate::project::Result;
use rusqlite::Transaction;

pub(crate) fn initialize(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(include_str!("schema.sql"))?;
    tx.execute_batch(super::retrieval::SCHEMA)?;
    Ok(())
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
