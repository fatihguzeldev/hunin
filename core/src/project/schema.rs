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
        transaction.execute_batch(SCHEMA)?;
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
        transaction.execute_batch(
            "ALTER TABLE investigations ADD COLUMN created_revision INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE runs ADD COLUMN created_revision INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE targets ADD COLUMN created_revision INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE sources ADD COLUMN created_revision INTEGER NOT NULL DEFAULT 0;",
        )?;
        transaction.execute_batch("CREATE INDEX IF NOT EXISTS records_run ON records(run,seq)")?;
    }
    if version < 3 {
        crate::control::migrate_owners(&transaction, version > 0)?;
    }
    if version < 4 {
        transaction.execute_batch(
            "ALTER TABLE project_info ADD COLUMN store_id TEXT;
             ALTER TABLE runs ADD COLUMN created_at_ms INTEGER;
             ALTER TABLE runs ADD COLUMN label TEXT;
             ALTER TABLE control_requests ADD COLUMN created_revision INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE control_requests ADD COLUMN intent_hash BLOB;
             CREATE INDEX runs_by_investigation ON runs(investigation);
             CREATE INDEX requests_in_run ON control_requests(run_id);",
        )?;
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

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS project_info(project_id TEXT PRIMARY KEY,revision INTEGER NOT NULL CHECK(revision>=0),metadata TEXT NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS investigations(id TEXT PRIMARY KEY,name TEXT NOT NULL,metadata TEXT NOT NULL,created_revision INTEGER NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS runs(id TEXT PRIMARY KEY,investigation TEXT NOT NULL REFERENCES investigations(id),conditions TEXT NOT NULL,created_revision INTEGER NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS control_scopes(run_id TEXT PRIMARY KEY REFERENCES runs(id),generation INTEGER NOT NULL,terminal TEXT) STRICT;
CREATE TABLE IF NOT EXISTS control_requests(caller TEXT NOT NULL,id TEXT NOT NULL,run_id TEXT NOT NULL REFERENCES runs(id),action TEXT NOT NULL,arguments TEXT NOT NULL,generation INTEGER NOT NULL,state TEXT NOT NULL,result TEXT,PRIMARY KEY(caller,id)) STRICT;
CREATE TABLE IF NOT EXISTS targets(run TEXT NOT NULL REFERENCES runs(id),id TEXT NOT NULL,identity TEXT NOT NULL,owned INTEGER NOT NULL CHECK(owned IN(0,1)),created_revision INTEGER NOT NULL,PRIMARY KEY(run,id)) STRICT;
CREATE TABLE IF NOT EXISTS sources(run TEXT NOT NULL REFERENCES runs(id),id TEXT NOT NULL,definition TEXT NOT NULL,closed INTEGER NOT NULL DEFAULT 0 CHECK(closed IN(0,1)),outcome TEXT,cutoff INTEGER,created_revision INTEGER NOT NULL,PRIMARY KEY(run,id)) STRICT;
CREATE TABLE IF NOT EXISTS source_schemas(run TEXT NOT NULL,source TEXT NOT NULL,name TEXT NOT NULL,version INTEGER NOT NULL,body TEXT NOT NULL,PRIMARY KEY(run,source,name,version),FOREIGN KEY(run,source) REFERENCES sources(run,id)) STRICT;
CREATE TABLE IF NOT EXISTS source_events(seq INTEGER PRIMARY KEY,run TEXT NOT NULL,source TEXT NOT NULL,kind TEXT NOT NULL,id TEXT NOT NULL,body TEXT NOT NULL,revision INTEGER NOT NULL,UNIQUE(run,source,kind,id),FOREIGN KEY(run,source) REFERENCES sources(run,id)) STRICT;
CREATE INDEX IF NOT EXISTS events_scope ON source_events(run,source,kind,revision,seq);
CREATE TABLE IF NOT EXISTS delivery_batches(run TEXT NOT NULL,source TEXT NOT NULL,id TEXT NOT NULL,digest BLOB NOT NULL,record_count INTEGER NOT NULL,revision INTEGER NOT NULL,PRIMARY KEY(run,source,id),FOREIGN KEY(run,source) REFERENCES sources(run,id)) STRICT;
CREATE TABLE IF NOT EXISTS records(seq INTEGER PRIMARY KEY,run TEXT NOT NULL,source TEXT NOT NULL,id TEXT NOT NULL,schema_name TEXT NOT NULL,schema_version INTEGER NOT NULL,subject TEXT NOT NULL,clock TEXT,start INTEGER,end INTEGER,uncertainty TEXT,function TEXT,location TEXT,operation TEXT,body TEXT NOT NULL,body_bytes INTEGER NOT NULL,revision INTEGER NOT NULL,UNIQUE(run,source,id),FOREIGN KEY(run,source) REFERENCES sources(run,id)) STRICT;
CREATE INDEX IF NOT EXISTS records_run ON records(run,seq);
CREATE INDEX IF NOT EXISTS records_source ON records(run,source,seq);
CREATE INDEX IF NOT EXISTS records_function ON records(run,function,seq);
CREATE INDEX IF NOT EXISTS records_operation ON records(run,operation,seq);
CREATE INDEX IF NOT EXISTS records_location ON records(run,location,seq);
CREATE INDEX IF NOT EXISTS records_time ON records(run,clock,start,seq);
CREATE TABLE IF NOT EXISTS record_fields(record INTEGER NOT NULL REFERENCES records(seq),name TEXT NOT NULL,value TEXT NOT NULL,PRIMARY KEY(record,name)) STRICT;
CREATE INDEX IF NOT EXISTS field_lookup ON record_fields(name,value,record);
CREATE TABLE IF NOT EXISTS contexts(seq INTEGER PRIMARY KEY,run TEXT NOT NULL REFERENCES runs(id),id TEXT NOT NULL,subject TEXT NOT NULL,origin TEXT NOT NULL,body TEXT NOT NULL,corrects TEXT,revision INTEGER NOT NULL,UNIQUE(run,id)) STRICT;
CREATE INDEX IF NOT EXISTS context_corrections ON contexts(run,corrects,revision);
CREATE TABLE IF NOT EXISTS relationships(seq INTEGER PRIMARY KEY,run TEXT NOT NULL REFERENCES runs(id),id TEXT NOT NULL,from_run TEXT NOT NULL,from_source TEXT NOT NULL,from_id TEXT NOT NULL,to_run TEXT NOT NULL,to_source TEXT NOT NULL,to_id TEXT NOT NULL,kind TEXT NOT NULL,origin TEXT NOT NULL,body TEXT NOT NULL,corrects TEXT,revision INTEGER NOT NULL,UNIQUE(run,id)) STRICT;
CREATE INDEX IF NOT EXISTS relations_forward ON relationships(from_run,from_source,from_id,revision,seq);
CREATE INDEX IF NOT EXISTS relations_reverse ON relationships(to_run,to_source,to_id,revision,seq);
CREATE INDEX IF NOT EXISTS relation_corrections ON relationships(run,corrects,revision);
"#;

#[cfg(test)]
mod tests;
