use std::{collections::BTreeSet, fs, io::ErrorKind, path::Path, sync::Arc};

use rusqlite::{Connection, OpenFlags, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{APPLICATION_ID, DATABASE_VERSION, Error, Project, Result, validate_project_id};

/// An opaque selection saved before a submission. The host checks access on each
/// call independently of the binding, including after a reconnect.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProjectBinding {
    project: String,
    store_id: String,
    location: String,
}

impl ProjectBinding {
    pub fn project_id(&self) -> &str {
        &self.project
    }

    pub(crate) fn store_id(&self) -> &str {
        &self.store_id
    }

    fn new(directory: &Path, project: &str, store_id: &str) -> Result<Self> {
        if store_id.len() != 32 || !store_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Invalid("invalid project store identity".into()));
        }
        // A database copied to another data root must require a new selection.
        let hash = Sha256::digest(directory.as_os_str().as_encoded_bytes());
        Ok(Self {
            project: project.to_owned(),
            store_id: store_id.to_owned(),
            location: format!("{hash:x}"),
        })
    }
}

/// Run in the opening transaction so a stale request cannot migrate or recover a
/// different store. Only explicit creation and legacy migration assign an id.
pub(super) fn bind(
    transaction: &Transaction<'_>,
    directory: &Path,
    id: &str,
    expected: Option<&ProjectBinding>,
) -> Result<ProjectBinding> {
    let store_id: String =
        transaction.query_row("SELECT store_id FROM project_info", [], |row| row.get(0))?;
    let binding = ProjectBinding::new(directory, id, &store_id)?;
    if expected.is_some_and(|value| *value != binding) {
        return Err(Error::ForeignProject);
    }
    Ok(binding)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProjectPage {
    pub items: Vec<String>,
    pub continuation: Option<String>,
}

impl Project {
    /// Resolve a host-authorized project id without migration, recovery or writes.
    /// A later operation must still present this binding to open_bound/open_read_only.
    pub fn discover_binding(root: impl AsRef<Path>, id: &str) -> Result<ProjectBinding> {
        validate_project_id(id)?;
        let projects = root.as_ref().join("projects");
        if !fs::symlink_metadata(&projects)?.is_dir() {
            return Err(Error::ForeignProject);
        }
        let _lease = super::maintenance::lease(&projects, id, true)?;
        let directory = projects.join(id);
        let db = inspect(&directory, id)?;
        if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != DATABASE_VERSION
        {
            return Err(Error::Invalid("project requires migration".into()));
        }
        let store: String =
            db.query_row("SELECT store_id FROM project_info", [], |row| row.get(0))?;
        ProjectBinding::new(&fs::canonicalize(directory)?, id, &store)
    }

    /// Open only an existing, current store. Never recover owners or allocate scratch.
    pub fn open_read_only(root: impl AsRef<Path>, binding: &ProjectBinding) -> Result<Self> {
        let id = binding.project_id();
        validate_project_id(id)?;
        let projects = root.as_ref().join("projects");
        if !fs::symlink_metadata(&projects)?.is_dir() {
            return Err(Error::ForeignProject);
        }
        let lease = super::maintenance::lease(&projects, id, true)?;
        let directory = projects.join(id);
        let mut connection = inspect(&directory, id)?;
        let directory = fs::canonicalize(directory)?;
        let tx = connection.transaction()?;
        if tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != DATABASE_VERSION
        {
            return Err(Error::Invalid("project requires migration".into()));
        }
        let selected = bind(&tx, &directory, id, Some(binding))?;
        tx.commit()?;
        Ok(Self {
            publications: None,
            inner: Arc::new(super::Inner {
                binding: selected,
                id: id.into(),
                directory,
                connection: std::sync::Mutex::new(connection),
                owner: Default::default(),
                _lease: lease,
            }),
        })
    }

    pub fn binding(&self) -> ProjectBinding {
        self.inner.binding.clone()
    }

    /// Reopen an existing selection without creating a missing project.
    pub fn open_bound(root: impl AsRef<Path>, binding: &ProjectBinding) -> Result<Self> {
        Self::load(
            root.as_ref(),
            binding.project_id(),
            super::OpenMode::Existing,
            Some(binding),
        )
    }

    /// Recheck the store at its current location, even for a long-lived handle.
    pub fn check_binding(&self, binding: &ProjectBinding) -> Result<()> {
        if self.inner.binding != *binding {
            return Err(Error::ForeignProject);
        }
        self.check_store(&inspect(self.directory(), self.id())?)
    }

    /// Rotate the store identity after an offline restore, before admitting any
    /// clients. The operator must close other processes first. A restored copy
    /// at the same path cannot otherwise be distinguished from its original.
    pub fn invalidate_bindings(self) -> Result<()> {
        if Arc::strong_count(&self.inner) != 1 {
            return Err(Error::Conflict("project handle is shared".into()));
        }
        self.check_binding(&self.inner.binding)?;
        self.transaction(|tx| {
            let active: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM control_owners)", [], |row| {
                    row.get(0)
                })?;
            if active {
                return Err(Error::Conflict("project still has control owners".into()));
            }
            tx.execute("UPDATE project_info SET store_id=?1", [Self::new_id()?])?;
            Ok(())
        })
    }

    /// List verified ids within one host-selected root. Each page sees the
    /// current directory and permissions. Explicitly open a selection before use.
    pub fn discover(
        root: impl AsRef<Path>,
        after: Option<&str>,
        limit: usize,
        allowed: impl Fn(&str) -> bool,
    ) -> Result<ProjectPage> {
        if !(1..=4096).contains(&limit) {
            return Err(Error::Invalid("project limit must be 1..=4096".into()));
        }
        if let Some(cursor) = after {
            validate_project_id(cursor)?;
        }
        let projects = root.as_ref().join("projects");
        match fs::symlink_metadata(&projects) {
            Ok(meta) if meta.is_dir() => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(ProjectPage {
                    items: vec![],
                    continuation: None,
                });
            }
            Ok(_) => return Err(Error::Invalid("expected a project directory".into())),
            Err(error) => return Err(error.into()),
        }
        // Directory iteration has no stable order. Keep only the smallest
        // eligible ids and one extra to determine whether a next page exists.
        let mut ids = BTreeSet::new();
        for entry in fs::read_dir(projects)? {
            let entry = entry?;
            let Ok(id) = entry.file_name().into_string() else {
                continue;
            };
            if validate_project_id(&id).is_err()
                || after.is_some_and(|last| id.as_str() <= last)
                || (ids.len() > limit && ids.last().is_some_and(|last| id >= *last))
                || !allowed(&id)
                || inspect(&entry.path(), &id).is_err()
            {
                continue;
            }
            ids.insert(id);
            if ids.len() > limit + 1 {
                ids.pop_last();
            }
        }
        let continuation = if ids.len() > limit {
            ids.pop_last();
            ids.last().cloned()
        } else {
            None
        };
        Ok(ProjectPage {
            items: ids.into_iter().collect(),
            continuation,
        })
    }
}

// A directory alone is not a project. Listing must not initialize, migrate,
// recover owners or create a missing database.
pub(super) fn inspect(directory: &Path, id: &str) -> Result<Connection> {
    let database = directory.join("project.sqlite");
    if !fs::symlink_metadata(directory)?.is_dir() || !fs::symlink_metadata(&database)?.is_file() {
        return Err(Error::ForeignProject);
    }
    let connection = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let app: i64 = connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if app != APPLICATION_ID || !(1..=DATABASE_VERSION).contains(&version) {
        return Err(Error::ForeignProject);
    }
    let stored: String =
        connection.query_row("SELECT project_id FROM project_info", [], |row| row.get(0))?;
    if stored != id {
        return Err(Error::ForeignProject);
    }
    Ok(connection)
}

#[cfg(test)]
mod lookup_tests {
    use super::*;
    #[test]
    fn selection_does_not_create_or_rebind_a_missing_store() {
        let data = tempfile::tempdir().unwrap();
        assert!(Project::discover_binding(data.path(), "missing").is_err());
        assert!(!data.path().join("projects").exists());
        let project = Project::create(data.path(), "demo").unwrap();
        let binding = Project::discover_binding(data.path(), "demo").unwrap();
        assert_eq!(binding, project.binding());
        assert!(Project::discover_binding(data.path(), "../demo").is_err());
        let snapshot = Project::open_read_only(data.path(), &binding).unwrap();
        assert_eq!(snapshot.revision().unwrap(), project.revision().unwrap());
    }
}
