mod storage;
pub use storage::{ScratchArea, SourceUsage, StorageReport, UnresolvedEffect};
mod discovery;
mod maintenance;
pub use discovery::{ProjectBinding, ProjectPage};

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type Result<T> = std::result::Result<T, Error>;
pub const MAX_VALUE_BYTES: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("invalid input: {location} expected {expected}")]
    RecordField {
        location: String,
        row: usize,
        path: Vec<Value>,
        expected: String,
    },
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("reference belongs to another project")]
    ForeignProject,
    #[error("not found: {0}")]
    NotFound(String),
    #[error("interrupted: {0}")]
    Interrupted(String),
    #[error("source is closed")]
    Closed,
    #[error("resource limit: {0}")]
    Limit(String),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Reference {
    pub project: String,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TargetRef {
    pub project: String,
    pub run: String,
    pub id: String,
}

#[derive(Clone)]
pub struct Project {
    inner: Arc<Inner>,
    pub(crate) publications: Option<std::sync::mpsc::SyncSender<()>>,
}

struct Inner {
    binding: ProjectBinding,
    id: String,
    directory: PathBuf,
    connection: Mutex<Connection>,
    owner: crate::control::OwnerSession,
    // Drop the connection and control locks before admitting maintenance.
    _lease: Option<fs::File>,
}

impl std::fmt::Debug for Project {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Project")
            .field("id", &self.id())
            .field("directory", &self.directory())
            .finish_non_exhaustive()
    }
}

const APPLICATION_ID: i64 = 0x4855_4e49;
const DATABASE_VERSION: i64 = 5;

fn validate_project_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(Error::Invalid(
            "project id must contain 1..=128 ascii letters, digits, '-' or '_'".into(),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum OpenMode {
    Existing,
    Create,
    New,
}

impl Project {
    pub fn new_id() -> Result<String> {
        let mut bytes = [0_u8; 16];
        getrandom::fill(&mut bytes).map_err(|error| Error::Interrupted(error.to_string()))?;
        Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    pub fn create(data_root: impl AsRef<Path>, id: &str) -> Result<Self> {
        Self::load(data_root.as_ref(), id, OpenMode::Create, None)
    }

    /// Explicit project creation cannot implicitly adopt an existing store.
    pub fn create_new(data_root: impl AsRef<Path>, id: &str) -> Result<Self> {
        Self::load(data_root.as_ref(), id, OpenMode::New, None)
    }

    pub fn open(data_root: impl AsRef<Path>, id: &str) -> Result<Self> {
        Self::load(data_root.as_ref(), id, OpenMode::Existing, None)
    }

    fn load(
        root: &Path,
        id: &str,
        mode: OpenMode,
        expected: Option<&ProjectBinding>,
    ) -> Result<Self> {
        validate_project_id(id)?;
        if rusqlite::version() != "3.54.1" {
            return Err(Error::Invalid(format!(
                "sqlite 3.54.1 is required, found {}",
                rusqlite::version()
            )));
        }
        let root = if root.is_absolute() {
            root.to_path_buf()
        } else {
            std::env::current_dir()?.join(root)
        };
        let mut directory = root.join("projects").join(id);
        let database = directory.join("project.sqlite");
        for path in [&root.join("projects"), &directory, &database] {
            match fs::symlink_metadata(path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(Error::Invalid(
                        "project data cannot be a symbolic link".into(),
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let create = mode != OpenMode::Existing;
        if mode == OpenMode::New {
            fs::create_dir_all(root.join("projects"))?;
            match fs::create_dir(&directory) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(Error::Conflict("project name already in use".into()));
                }
                result => result?,
            }
        } else if create {
            fs::create_dir_all(&directory)?;
        }
        if !create && !database.is_file() {
            return Err(Error::NotFound(format!("project {id}")));
        }
        let lease = maintenance::lease(&root.join("projects"), id, false)?;
        directory = fs::canonicalize(directory)?;
        let database = directory.join("project.sqlite");
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | if create {
                OpenFlags::SQLITE_OPEN_CREATE
            } else {
                OpenFlags::empty()
            };
        let mut connection = Connection::open_with_flags(&database, flags)?;
        connection.busy_timeout(Duration::from_secs(2))?;
        // Keep schema inspection, identity checks and migration in the same
        // transaction when several processes first open an older project.
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let app: i64 = transaction.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i64 =
            transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let tables: i64 = transaction.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get(0),
        )?;
        if tables == 0 && create && app == 0 && version == 0 {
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
        let stored: String =
            transaction.query_row("SELECT project_id FROM project_info", [], |row| row.get(0))?;
        if stored != id {
            return Err(Error::ForeignProject);
        }
        if version == 1 {
            transaction.execute_batch("ALTER TABLE investigations ADD COLUMN created_revision INTEGER NOT NULL DEFAULT 0; ALTER TABLE runs ADD COLUMN created_revision INTEGER NOT NULL DEFAULT 0; ALTER TABLE targets ADD COLUMN created_revision INTEGER NOT NULL DEFAULT 0; ALTER TABLE sources ADD COLUMN created_revision INTEGER NOT NULL DEFAULT 0;")?;
            transaction
                .execute_batch("CREATE INDEX IF NOT EXISTS records_run ON records(run,seq)")?;
        }
        if version < 3 {
            transaction.execute_batch(crate::control::OWNER_SCHEMA)?;
            // An older writer may still be alive. Its database carries no
            // ownership witness that would justify closing a request or source.
            if version > 0 && transaction.execute("UPDATE control_requests SET result=json_object('owner_liveness','unknown','reason','this request predates execution-owner tracking') WHERE state IN ('accepted','dispatched') AND result IS NULL", [])? > 0 {
                bump_revision(&transaction)?;
            }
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
            transaction.execute("UPDATE project_info SET store_id=?1", [Self::new_id()?])?;
        }
        let binding = discovery::bind(&transaction, &directory, id, expected)?;
        if version < 5 {
            if version > 0 {
                crate::control::verify_stopped(&transaction, &directory)?;
            }
            crate::knowledge::schema::migrate(&transaction, version > 0)?;
            transaction.pragma_update(None, "user_version", DATABASE_VERSION)?;
        }
        transaction.commit()?;
        configure(&connection)?;
        let temporary = directory.join("tmp");
        if fs::symlink_metadata(&temporary).is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return Err(Error::Invalid(
                "project temporary directory cannot be a symbolic link".into(),
            ));
        }
        fs::create_dir_all(&temporary)?;
        let project = Self {
            publications: None,
            inner: Arc::new(Inner {
                binding,
                id: id.to_owned(),
                directory,
                connection: Mutex::new(connection),
                owner: Default::default(),
                _lease: lease,
            }),
        };
        project.recover_interrupted()?;
        Ok(project)
    }

    pub(crate) fn owner_session(&self) -> &crate::control::OwnerSession {
        &self.inner.owner
    }

    pub fn id(&self) -> &str {
        &self.inner.id
    }
    pub fn directory(&self) -> &Path {
        &self.inner.directory
    }
    pub fn reference(&self, id: impl Into<String>) -> Reference {
        Reference {
            project: self.id().to_owned(),
            id: id.into(),
        }
    }

    pub(crate) fn check_reference(&self, reference: &Reference) -> Result<()> {
        if reference.project != self.id() {
            return Err(Error::ForeignProject);
        }
        validate_id(&reference.id)
    }

    pub(crate) fn check_run(&self, run: &Reference) -> Result<()> {
        self.check_reference(run)?;
        self.with_connection(|connection| require_id(connection, "runs", &run.id))
    }

    pub(crate) fn with_connection<T>(
        &self,
        action: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        let mut connection = self
            .inner
            .connection
            .lock()
            .map_err(|_| Error::Interrupted("project connection was poisoned".into()))?;
        action(&mut connection)
    }

    pub(crate) fn check_store(&self, connection: &Connection) -> Result<()> {
        let matches: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM project_info WHERE project_id=?1 AND store_id=?2)",
            params![self.id(), self.inner.binding.store_id()],
            |row| row.get(0),
        )?;
        if !matches {
            return Err(Error::ForeignProject);
        }
        Ok(())
    }

    pub(crate) fn transaction<T>(
        &self,
        action: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.with_connection(|connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            self.check_store(&transaction)?;
            let before = self
                .publications
                .as_ref()
                .map(|_| revision(&transaction))
                .transpose()?;
            let result = action(&transaction)?;
            crate::knowledge::schema::checkpoint(&transaction)?;
            let published = match before {
                Some(start) => start != revision(&transaction)?,
                None => false,
            };
            transaction.commit()?;
            // A full channel already has a wake-up pending. Never wait for the index.
            if published && let Some(wake) = &self.publications {
                let _ = wake.try_send(());
            }
            Ok(result)
        })
    }

    pub fn revision(&self) -> Result<u64> {
        self.with_connection(|connection| revision(connection))
    }

    pub fn metadata(&self) -> Result<Value> {
        self.with_connection(|connection| {
            let body: String =
                connection.query_row("SELECT metadata FROM project_info", [], |row| row.get(0))?;
            Ok(serde_json::from_str(&body)?)
        })
    }

    pub fn set_metadata(&self, metadata: Value) -> Result<u64> {
        self.replace_metadata(None, metadata)
    }

    /// Compare against the reviewed project revision inside the write transaction.
    pub fn set_metadata_at(&self, expected: u64, metadata: Value) -> Result<u64> {
        self.replace_metadata(Some(expected), metadata)
    }

    fn replace_metadata(&self, expected: Option<u64>, metadata: Value) -> Result<u64> {
        let body = encode_bounded(&metadata)?;
        self.transaction(|transaction| {
            if let Some(expected) = expected
                && revision(transaction)? != expected
            {
                return Err(Error::Conflict("stale project metadata review".into()));
            }
            transaction.execute("UPDATE project_info SET metadata=?1", [&body])?;
            bump_revision(transaction)
        })
    }

    pub fn create_investigation(&self, id: &str, name: &str, metadata: Value) -> Result<Reference> {
        validate_id(id)?;
        validate_name(name)?;
        let body = encode_bounded(&metadata)?;
        self.transaction(|transaction| {
            let existing: Option<(String, String)> = transaction
                .query_row(
                    "SELECT name,metadata FROM investigations WHERE id=?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some(existing) = existing {
                if existing != (name.to_owned(), body.clone()) {
                    return Err(Error::Conflict(format!("investigation {id}")));
                }
            } else {
                insert_investigation(transaction, id, name, &body, bump_revision(transaction)?)?;
            }
            Ok(self.reference(id))
        })
    }

    pub fn create_run(
        &self,
        investigation: &Reference,
        id: &str,
        conditions: Value,
    ) -> Result<Reference> {
        self.check_reference(investigation)?;
        validate_id(id)?;
        let body = encode_bounded(&conditions)?;
        self.transaction(|transaction| {
            require_id(transaction, "investigations", &investigation.id)?;
            let existing: Option<(String, String)> = transaction
                .query_row(
                    "SELECT investigation,conditions FROM runs WHERE id=?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some(existing) = existing {
                if existing != (investigation.id.clone(), body.clone()) {
                    return Err(Error::Conflict(format!("run {id}")));
                }
            } else {
                insert_run(
                    transaction,
                    id,
                    &investigation.id,
                    &body,
                    None,
                    bump_revision(transaction)?,
                )?;
            }
            Ok(self.reference(id))
        })
    }

    pub fn register_target(
        &self,
        run: &Reference,
        id: &str,
        identity: Value,
        owned: bool,
    ) -> Result<TargetRef> {
        self.check_reference(run)?;
        validate_id(id)?;
        let body = encode_bounded(&identity)?;
        self.transaction(|transaction| {
            require_id(transaction, "runs", &run.id)?;
            let existing: Option<(String, bool)> = transaction
                .query_row(
                    "SELECT identity,owned FROM targets WHERE run=?1 AND id=?2",
                    params![run.id, id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some(existing) = existing {
                if existing != (body.clone(), owned) {
                    return Err(Error::Conflict(format!("target {id}")));
                }
            } else {
                ensure_run_active(transaction, &run.id)?;
                let revision = bump_revision(transaction)?;
                transaction.execute(
                    "INSERT INTO targets(run,id,identity,owned,created_revision) VALUES (?1,?2,?3,?4,?5)",
                    params![run.id, id, body, owned, revision],
                )?;
            }
            Ok(TargetRef { project: self.id().to_owned(), run: run.id.clone(), id: id.to_owned() })
        })
    }

    pub fn run_conditions(&self, run: &Reference) -> Result<Value> {
        self.check_reference(run)?;
        self.with_connection(|connection| {
            let body: String = connection
                .query_row(
                    "SELECT conditions FROM runs WHERE id=?1",
                    [&run.id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| Error::NotFound(format!("run {}", run.id)))?;
            Ok(serde_json::from_str(&body)?)
        })
    }
}

fn configure(connection: &Connection) -> Result<()> {
    let valid: bool = connection.query_row("SELECT sqlite_compileoption_used('TEMP_STORE=3') AND sqlite_compileoption_used('STMTJRNL_SPILL=-1')",[],|row|row.get(0))?;
    if !valid {
        return Err(Error::Invalid(
            "sqlite needs TEMP_STORE=3 and STMTJRNL_SPILL=-1 build flags".into(),
        ));
    }
    connection.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF; PRAGMA cache_size=-8192;")?;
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

pub(crate) fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 4096 {
        return Err(Error::Invalid(
            "investigation name must contain 1..=4096 bytes".into(),
        ));
    }
    Ok(())
}

pub(crate) fn insert_investigation(
    tx: &Transaction<'_>,
    id: &str,
    name: &str,
    metadata: &str,
    revision: u64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO investigations(id,name,metadata,created_revision) VALUES (?1,?2,?3,?4)",
        params![id, name, metadata, revision],
    )?;
    Ok(())
}

pub(crate) fn insert_run(
    tx: &Transaction<'_>,
    id: &str,
    investigation: &str,
    conditions: &str,
    label: Option<&str>,
    revision: u64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO runs(id,investigation,conditions,created_revision,created_at_ms,label)
         VALUES (?1,?2,?3,?4,CAST(unixepoch('subsec')*1000 AS INTEGER),?5)",
        params![id, investigation, conditions, revision, label],
    )?;
    Ok(())
}

pub(crate) fn validate_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "identifier must contain 1..=256 non-control bytes".into(),
        ));
    }
    Ok(())
}

pub(crate) fn canonical(value: Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, value)| (key, canonical(value)))
                .collect::<std::collections::BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        Value::Array(array) => Value::Array(array.into_iter().map(canonical).collect()),
        value => value,
    }
}

pub(crate) fn encode_bounded(value: &impl Serialize) -> Result<String> {
    let first = bounded_json(value)?;
    let value: Value = serde_json::from_slice(&first)?;
    let bytes = bounded_json(&canonical(value))?;
    String::from_utf8(bytes)
        .map_err(|_| Error::Invalid("json serializer returned invalid utf8".into()))
}

fn bounded_json(value: &impl Serialize) -> Result<Vec<u8>> {
    struct Buffer {
        bytes: Vec<u8>,
        exceeded: bool,
        depth: usize,
        in_string: bool,
        escape: bool,
    }
    impl std::io::Write for Buffer {
        fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
            if input.len() > MAX_VALUE_BYTES.saturating_sub(self.bytes.len()) {
                self.exceeded = true;
                return Err(std::io::Error::other("structured value exceeds limit"));
            }
            for &byte in input {
                if self.in_string {
                    if self.escape {
                        self.escape = false;
                    } else if byte == b'\\' {
                        self.escape = true;
                    } else if byte == b'"' {
                        self.in_string = false;
                    }
                } else {
                    match byte {
                        b'"' => self.in_string = true,
                        b'[' | b'{' => {
                            self.depth += 1;
                            if self.depth > 120 {
                                self.exceeded = true;
                                return Err(std::io::Error::other(
                                    "structured value nesting exceeds limit",
                                ));
                            }
                        }
                        b']' | b'}' => self.depth = self.depth.saturating_sub(1),
                        _ => {}
                    }
                }
            }
            self.bytes.extend_from_slice(input);
            Ok(input.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = Buffer {
        bytes: Vec::new(),
        exceeded: false,
        depth: 0,
        in_string: false,
        escape: false,
    };
    if let Err(error) = serde_json::to_writer(&mut buffer, value) {
        return if buffer.exceeded {
            Err(Error::Limit(
                "structured value exceeds 1 mib or 120 nesting levels".into(),
            ))
        } else {
            Err(error.into())
        };
    }
    Ok(buffer.bytes)
}

pub(crate) fn revision(connection: &Connection) -> Result<u64> {
    let value: i64 =
        connection.query_row("SELECT revision FROM project_info", [], |row| row.get(0))?;
    u64::try_from(value).map_err(|_| Error::Invalid("negative project revision".into()))
}

pub(crate) fn bump_revision(transaction: &Transaction<'_>) -> Result<u64> {
    if transaction.execute(
        "UPDATE project_info SET revision=revision+1 WHERE revision<9223372036854775807",
        [],
    )? != 1
    {
        return Err(Error::Limit("project revision exhausted".into()));
    }
    revision(transaction)
}

pub(crate) fn require_id(connection: &Connection, table: &str, id: &str) -> Result<()> {
    let sql = match table {
        "runs" => "SELECT 1 FROM runs WHERE id=?1",
        "investigations" => "SELECT 1 FROM investigations WHERE id=?1",
        _ => return Err(Error::Invalid("invalid identifier owner".into())),
    };
    if connection
        .query_row(sql, [id], |row| row.get::<_, i64>(0))
        .optional()?
        .is_none()
    {
        return Err(Error::NotFound(format!("{table}/{id}")));
    }
    Ok(())
}

pub(crate) fn ensure_run_active(connection: &Connection, run: &str) -> Result<()> {
    require_id(connection, "runs", run)?;
    let terminal: Option<Option<String>> = connection
        .query_row(
            "SELECT terminal FROM control_scopes WHERE run_id=?1",
            [run],
            |row| row.get(0),
        )
        .optional()?;
    if terminal.flatten().is_some() {
        return Err(Error::Conflict(
            "run is terminal; new work needs a new run".into(),
        ));
    }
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
mod tests {
    use super::*;
    use serde_json::json;

    fn remove_v5(db: &Connection) -> Result<()> {
        db.execute_batch(
            "DROP INDEX search_launches; DROP INDEX search_runs; DROP INDEX search_run_names;
             DROP INDEX search_inquiries; DROP INDEX search_source_declarations_v2;
             DROP TABLE search_postings; DROP TABLE search_state;
             DROP TRIGGER request_insert; DROP TRIGGER request_update;
             DROP TABLE changed_requests; DROP TABLE knowledge_controls;
             DROP TABLE knowledge_meta; DROP TABLE knowledge_edges;
             DROP TABLE knowledge_heads; DROP TABLE knowledge_receipts;
             DROP TABLE knowledge_entries;
             PRAGMA user_version=4;",
        )?;
        Ok(())
    }

    fn remove_v4(db: &Connection) -> Result<()> {
        remove_v5(db)?;
        db.execute_batch(
            "DROP INDEX runs_by_investigation;
             DROP INDEX requests_in_run;
             ALTER TABLE project_info DROP COLUMN store_id;
             ALTER TABLE runs DROP COLUMN created_at_ms;
             ALTER TABLE runs DROP COLUMN label;
             ALTER TABLE control_requests DROP COLUMN created_revision;
             ALTER TABLE control_requests DROP COLUMN intent_hash;
             PRAGMA user_version=3;",
        )?;
        Ok(())
    }

    #[test]
    fn upgrading_v3_preserves_owner_witness_and_does_not_invent_history() {
        use crate::control::{Action, Controller, RequestId};
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "p").unwrap();
        let inv = p.create_investigation("i", "test", json!({})).unwrap();
        let run = p.create_run(&inv, "r", json!({})).unwrap();
        let key = RequestId {
            project: "p".into(),
            caller: "legacy".into(),
            id: "start".into(),
        };
        let c = Controller::new(p.clone());
        c.accept(&key, &run, Action::Launch, json!({})).unwrap();
        c.dispatch(&key).unwrap();
        p.with_connection(|db| remove_v4(db)).unwrap();
        assert!(matches!(
            Project::open(dir.path(), "p"),
            Err(Error::Conflict(_))
        ));
        drop(c);
        drop(p);
        let migrated = Project::open(dir.path(), "p").unwrap();
        let status = Controller::new(migrated.clone()).lookup(&key).unwrap();
        assert_eq!(status.state, "uncertain");
        assert_eq!(status.result.unwrap()["cleanup_pending"], true);
        migrated
            .with_connection(|db| {
                let old: bool = db.query_row(
                    "SELECT created_at_ms IS NULL AND label IS NULL FROM runs",
                    [],
                    |row| row.get(0),
                )?;
                assert!(old);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn legacy_dispatch_without_an_owner_witness_remains_explicitly_unknown() {
        use crate::control::{Action, Controller, RequestId};
        let dir = tempfile::tempdir().unwrap();
        let project = Project::create(dir.path(), "p").unwrap();
        let investigation = project
            .create_investigation("i", "legacy", json!({}))
            .unwrap();
        let run = project.create_run(&investigation, "r", json!({})).unwrap();
        let request = RequestId {
            project: "p".into(),
            caller: "agent".into(),
            id: "work".into(),
        };
        let control = Controller::new(project.clone());
        control
            .accept(&request, &run, Action::Launch, json!({}))
            .unwrap();
        control.dispatch(&request).unwrap();
        project.with_connection(|db| {
            remove_v4(db)?;
            db.execute_batch("DROP TABLE owned_sources; DROP TABLE control_owners; DROP INDEX control_requests_by_run; PRAGMA user_version=2")?;
            Ok(())
        }).unwrap();
        drop(control);
        drop(project);
        let controller = Controller::new(Project::open(dir.path(), "p").unwrap());
        let old = controller.lookup(&request).unwrap();
        assert_eq!(old.state, "dispatched");
        assert_eq!(old.result.unwrap()["owner_liveness"], "unknown");
        assert!(controller.dispatch(&request).is_err());
    }

    #[test]
    fn prior_catalog_schema_migrates_atomically_and_preserves_identity() {
        let directory = tempfile::tempdir().unwrap();
        let project = Project::create(directory.path(), "p").unwrap();
        let investigation = project
            .create_investigation("i", "retained", json!({"known":true}))
            .unwrap();
        project.create_run(&investigation, "r", json!({})).unwrap();
        let before = project.revision().unwrap();
        project.with_connection(|connection|{
            remove_v4(connection)?;
            connection.execute_batch("DROP INDEX records_run; ALTER TABLE investigations DROP COLUMN created_revision; ALTER TABLE runs DROP COLUMN created_revision; ALTER TABLE targets DROP COLUMN created_revision; ALTER TABLE sources DROP COLUMN created_revision; PRAGMA user_version=1;")?;Ok(())
        }).unwrap();
        drop(project);
        let reopened = Project::open(directory.path(), "p").unwrap();
        assert_eq!(reopened.revision().unwrap(), before + 1);
        let history = crate::knowledge::Store::new(reopened.clone());
        assert!(
            history
                .resolve(&json!({"kind":"run","id":"r","view":0}))
                .is_err()
        );
        let migrated = history
            .resolve(&json!({"kind":"run","id":"r","view":before+1}))
            .unwrap();
        assert!(migrated["revision"].is_null());
        let page = reopened
            .investigations(crate::query::QueryLimits::default(), None)
            .unwrap();
        assert_eq!(
            page.items[0].metadata.value.as_ref().unwrap()["known"],
            true
        );
        assert_eq!(
            reopened
                .runs(&investigation, crate::query::QueryLimits::default(), None)
                .unwrap()
                .items[0]
                .reference
                .id,
            "r"
        );
        reopened
            .with_connection(|connection| {
                assert_eq!(
                    connection.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?,
                    DATABASE_VERSION
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn revision_exhaustion_and_deep_values_leave_no_mutation() {
        let directory = tempfile::tempdir().unwrap();
        let project = Project::create(directory.path(), "p").unwrap();
        let mut nested = json!(null);
        for _ in 0..150 {
            nested = json!([nested]);
        }
        assert!(matches!(project.set_metadata(nested), Err(Error::Limit(_))));
        assert_eq!(project.revision().unwrap(), 0);
        project
            .with_connection(|connection| {
                connection.execute("UPDATE project_info SET revision=?1", [i64::MAX])?;
                Ok(())
            })
            .unwrap();
        assert!(matches!(
            project.set_metadata(json!({"lost":true})),
            Err(Error::Limit(_))
        ));
        assert_eq!(project.metadata().unwrap(), json!({}));
        assert!(matches!(
            project.create_investigation("i", "exhausted", json!({})),
            Err(Error::Limit(_))
        ));
        project
            .with_connection(|connection| {
                assert_eq!(
                    connection
                        .query_row("SELECT count(*) FROM investigations", [], |row| row
                            .get::<_, i64>(0))?,
                    0
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn interrupted_upgrade_preserves_legacy_evidence_without_backdating_outcomes() {
        use crate::{
            control::{Controller, Investigation, NewRun, RunIntent, RunRequest, Submission},
            knowledge::Store,
        };
        let root = tempfile::tempdir().unwrap();
        let p = Project::create(root.path(), "p").unwrap();
        let binding = p.binding();
        let control = Controller::new(p.clone());
        let launch = || {
            let request = RunRequest {
                project: p.binding(),
                request_id: Some(Project::new_id().unwrap()),
                intent: RunIntent::Capture {
                    run: NewRun {
                        investigation: Investigation::New {
                            name: "same".into(),
                            metadata: json!({}),
                        },
                        conditions: json!({}),
                        label: Some("same".into()),
                    },
                    arguments: json!({}),
                },
            };
            let Submission::Accepted(first) = control.submit(request).unwrap() else {
                panic!()
            };
            control.dispatch(&first.outcome.request).unwrap()
        };
        let completed = launch();
        control
            .complete(
                &completed.request,
                completed.generation,
                true,
                json!({"count":3}),
            )
            .unwrap();
        let active = launch();
        let before = p.revision().unwrap();
        let path = p.directory().join("project.sqlite");
        p.with_connection(|db|{
            remove_v5(db)?;
            db.execute_batch("CREATE TRIGGER interrupt BEFORE UPDATE ON project_info BEGIN SELECT RAISE(ABORT,'interrupted'); END;")?;
            Ok(())
        }).unwrap();
        drop(control);
        drop(p);
        assert_eq!(
            Project::discover(root.path(), None, 1, |_| true)
                .unwrap()
                .items,
            ["p"]
        );
        assert!(Project::open_read_only(root.path(), &binding).is_err());
        assert!(Project::open_bound(root.path(), &binding).is_err());
        let db = Connection::open(&path).unwrap();
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            4
        );
        assert_eq!(revision(&db).unwrap(), before);
        assert!(
            !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='knowledge_entries')",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
        );
        db.execute_batch("DROP TRIGGER interrupt;").unwrap();
        drop(db);
        let store = Store::new(Project::open_bound(root.path(), &binding).unwrap());
        assert!(store.launch(&active.run, before).unwrap().is_none());
        assert!(store.launch(&completed.run, before).unwrap().is_none());
        let legacy = store.launch(&active.run, before + 1).unwrap().unwrap();
        assert_eq!(legacy["state"], "dispatched");
        assert_eq!(legacy["id"], active.request.id);
        let done = store.launch(&completed.run, before + 1).unwrap().unwrap();
        assert_eq!(done["result"]["count"], 3);
        assert_eq!(done["id"], completed.request.id);
        assert_eq!(
            store.launch(&active.run, before + 2).unwrap().unwrap()["state"],
            "uncertain"
        );
        assert!(store.receipts(None, None, None, 64).unwrap().is_empty());
    }
}
