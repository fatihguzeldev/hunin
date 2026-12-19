use rusqlite::{Connection, TransactionBehavior};
use std::path::Path;

use super::{Error, Project, ProjectBinding, Result, discovery, open::OpenMode};

const APPLICATION_ID: i64 = 0x4855_4e49;
pub(super) const DATABASE_VERSION: i64 = 5;

fn header(db: &Connection) -> Result<(i64, i64)> {
    Ok((
        db.pragma_query_value(None, "application_id", |row| row.get(0))?,
        db.pragma_query_value(None, "user_version", |row| row.get(0))?,
    ))
}

fn check_identity(db: &Connection, id: &str) -> Result<()> {
    let stored: String =
        db.query_row("SELECT project_id FROM project_info", [], |row| row.get(0))?;
    if stored != id {
        return Err(Error::ForeignProject);
    }
    Ok(())
}

pub(super) fn verify(db: &Connection, id: &str) -> Result<()> {
    let (app, version) = header(db)?;
    if app != APPLICATION_ID || !(1..=DATABASE_VERSION).contains(&version) {
        return Err(Error::ForeignProject);
    }
    check_identity(db, id)
}

pub(super) fn require_current(db: &Connection) -> Result<()> {
    if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != DATABASE_VERSION {
        return Err(Error::Invalid("project requires migration".into()));
    }
    Ok(())
}

pub(super) fn initialize(
    connection: &mut Connection,
    directory: &Path,
    id: &str,
    mode: OpenMode,
    expected: Option<&ProjectBinding>,
) -> Result<ProjectBinding> {
    // keep schema inspection, identity checks and migration in the same
    // transaction when several processes first open an older project.
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (app, version) = header(&transaction)?;
    let tables: i64 = transaction.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        [],
        |row| row.get(0),
    )?;
    if tables == 0 && mode != OpenMode::Existing && app == 0 && version == 0 {
        transaction.execute_batch(include_str!("schema.sql"))?;
        transaction.execute(
            "INSERT INTO project_info(project_id,revision,metadata) VALUES (?1,0,'{}')",
            [id],
        )?;
        transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
    } else if mode == OpenMode::New {
        return Err(Error::Conflict("project already exists".into()));
    } else if app != APPLICATION_ID || !(1..=DATABASE_VERSION).contains(&version) {
        return Err(Error::Invalid(
            "unknown project database or incompatible schema".into(),
        ));
    }
    check_identity(&transaction, id)?;
    if version == 1 {
        transaction.execute_batch(include_str!("migrations/v2.sql"))?;
    }
    if version < 3 {
        crate::control::migrate_owners(&transaction, version > 0)?;
    }
    if version < 4 {
        transaction.execute_batch(include_str!("migrations/v4.sql"))?;
        transaction.execute("UPDATE project_info SET store_id=?1", [Project::new_id()?])?;
    }
    let binding = discovery::bind(&transaction, directory, id, expected)?;
    if version < 5 {
        if version > 0 {
            crate::control::verify_stopped(&transaction, directory)?;
        }
        crate::knowledge::schema::migrate(&transaction, version > 0)?;
        transaction.pragma_update(None, "user_version", DATABASE_VERSION)?;
    }
    transaction.commit()?;
    Ok(binding)
}

pub(super) fn configure(connection: &Connection) -> Result<()> {
    let valid: bool = connection.query_row(
        "SELECT sqlite_compileoption_used('TEMP_STORE=3')
            AND sqlite_compileoption_used('STMTJRNL_SPILL=-1')",
        [],
        |row| row.get(0),
    )?;
    if !valid {
        return Err(Error::Invalid(
            "sqlite needs TEMP_STORE=3 and STMTJRNL_SPILL=-1 build flags".into(),
        ));
    }
    connection.execute_batch(
        "PRAGMA temp_store=MEMORY;
         PRAGMA foreign_keys=ON;
         PRAGMA synchronous=FULL;
         PRAGMA trusted_schema=OFF;
         PRAGMA cache_size=-8192;",
    )?;
    let mode: String = connection.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    if mode != "wal" {
        return Err(Error::Invalid(
            "project database requires local WAL support".into(),
        ));
    }
    #[cfg(target_os = "macos")]
    connection.execute_batch("PRAGMA fullfsync=ON;")?;
    connection.set_limit(
        rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH,
        2 * 1024 * 1024,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
