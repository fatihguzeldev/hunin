use rusqlite::{Connection, TransactionBehavior};
use std::path::Path;

use super::{Error, Project, ProjectBinding, Result, discovery, open::OpenMode};

const APPLICATION_ID: i64 = 0x4855_4e49;
const DATABASE_VERSION: i64 = 6;

fn header(db: &Connection) -> Result<(i64, i64)> {
    Ok((
        db.pragma_query_value(None, "application_id", |row| row.get(0))?,
        db.pragma_query_value(None, "user_version", |row| row.get(0))?,
    ))
}

pub(super) fn verify(db: &Connection, id: &str) -> Result<()> {
    let (app, version) = header(db)?;
    if app != APPLICATION_ID {
        return Err(Error::ForeignProject);
    }
    if version != DATABASE_VERSION {
        return Err(Error::Invalid(format!(
            "unsupported project schema {version}, expected {DATABASE_VERSION}"
        )));
    }
    let stored: String =
        db.query_row("SELECT project_id FROM project_info", [], |row| row.get(0))?;
    if stored != id {
        return Err(Error::ForeignProject);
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
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if mode != OpenMode::Existing
        && header(&transaction)? == (0, 0)
        && !transaction.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
            r.get::<_, bool>(0)
        })?
    {
        transaction.execute_batch(include_str!("schema.sql"))?;
        transaction.execute_batch(crate::control::OWNER_SCHEMA)?;
        crate::knowledge::schema::initialize(&transaction)?;
        transaction.execute(
            "INSERT INTO project_info(project_id, revision, metadata, store_id) VALUES (?1, 0, '{}', ?2)",
            [id, &Project::new_id()?],
        )?;
        transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
        transaction.pragma_update(None, "user_version", DATABASE_VERSION)?;
    } else if mode == OpenMode::New {
        return Err(Error::Conflict("project already exists".into()));
    }
    let binding = discovery::bind(&transaction, directory, id, expected)?;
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
         PRAGMA wal_autocheckpoint=10000;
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
