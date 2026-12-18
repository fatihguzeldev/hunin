mod storage;
pub use storage::{ScratchArea, SourceUsage, StorageReport, UnresolvedEffect};
mod discovery;
mod maintenance;
mod schema;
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
    _lease: Option<crate::lease::FileLease>,
}

impl std::fmt::Debug for Project {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Project")
            .field("id", &self.id())
            .field("directory", &self.directory())
            .finish_non_exhaustive()
    }
}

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
        let projects = root.join("projects");
        let directory = projects.join(id);
        let database = directory.join("project.sqlite");
        for path in [&projects, &directory, &database] {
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
        if create {
            fs::create_dir_all(&projects)?;
        } else if !database.is_file() {
            return Err(Error::NotFound(format!("project {id}")));
        }
        let lease = maintenance::lease(&projects, id, false)?;
        if create {
            match fs::create_dir(&directory) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if mode == OpenMode::New {
                        return Err(Error::Conflict("project name already in use".into()));
                    }
                    if !fs::symlink_metadata(&directory)?.is_dir() {
                        return Err(Error::ForeignProject);
                    }
                }
                result => result?,
            }
        }
        let directory = fs::canonicalize(directory)?;
        let database = directory.join("project.sqlite");
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | if create {
                OpenFlags::SQLITE_OPEN_CREATE
            } else {
                OpenFlags::empty()
            };
        let mut connection = Connection::open_with_flags(&database, flags)?;
        connection.busy_timeout(Duration::from_secs(2))?;
        let binding = schema::initialize(&mut connection, &directory, id, mode, expected)?;
        schema::configure(&connection)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
}
