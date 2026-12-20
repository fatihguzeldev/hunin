mod catalog;
mod discovery;
mod maintenance;
mod open;
mod schema;
mod storage;
mod value;

pub(crate) use catalog::{
    allocate_investigation, allocate_run, ensure_run_active, require_investigation, require_run,
    validate_name,
};
pub use discovery::{ProjectBinding, ProjectPage};
pub use storage::{ScratchArea, SourceUsage, StorageReport, UnresolvedEffect};
pub use value::MAX_VALUE_BYTES;
pub(crate) use value::{encode_bounded, write_bounded};

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type Result<T> = std::result::Result<T, Error>;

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
    pub(crate) publications: Option<crate::knowledge::Indexer>,
}

struct Inner {
    binding: ProjectBinding,
    directory: PathBuf,
    connection: Mutex<Connection>,
    owner: crate::control::OwnerSession,
    // drop the connection and control locks before admitting maintenance.
    _lease: crate::lease::FileLease,
}

impl std::fmt::Debug for Project {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Project")
            .field("id", &self.id())
            .field("directory", &self.directory())
            .finish_non_exhaustive()
    }
}

fn valid_store_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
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

impl Project {
    pub fn new_id() -> Result<String> {
        let mut bytes = [0_u8; 16];
        getrandom::fill(&mut bytes).map_err(|error| Error::Interrupted(error.to_string()))?;
        Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    pub(crate) fn owner_session(&self) -> &crate::control::OwnerSession {
        &self.inner.owner
    }

    pub fn id(&self) -> &str {
        self.inner.binding.project_id()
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
        self.with_connection(|connection| require_run(connection, &run.id))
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
            // a full channel already has a wake-up pending. never wait for the index.
            if published && let Some(wake) = &self.publications {
                wake.publish();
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

    /// compare against the reviewed project revision inside the write transaction.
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
}

pub(crate) fn validate_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "identifier must contain 1..=256 non-control bytes".into(),
        ));
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn project_writers_use_full_sync_and_the_same_checkpoint_interval() -> Result<()> {
        let root = tempfile::tempdir()?;
        let project = Project::create(root.path(), "p")?;
        let reopened = Project::open_bound(root.path(), &project.binding())?;
        let index = Project::open_for_index(project.directory(), &project.binding())?;
        for writer in [project, reopened, index] {
            writer.with_connection(|db| {
                let setting = |name| db.pragma_query_value(None, name, |row| row.get::<_, i64>(0));
                assert_eq!(setting("synchronous")?, 2);
                assert_eq!(setting("wal_autocheckpoint")?, 10_000);
                Ok(())
            })?;
        }
        Ok(())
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
}
