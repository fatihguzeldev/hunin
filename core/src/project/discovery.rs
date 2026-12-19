use std::{collections::BTreeMap, fs, io::ErrorKind, path::Path, sync::Arc};

use rusqlite::{Connection, OpenFlags, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Error, Project, Result, schema, validate_project_id};

/// an opaque selection saved before a submission. the host checks access on each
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
        // a database copied to another data root must require a new selection.
        let hash = Sha256::digest(directory.as_os_str().as_encoded_bytes());
        Ok(Self {
            project: project.to_owned(),
            store_id: store_id.to_owned(),
            location: format!("{hash:x}"),
        })
    }
}

/// check the selected store in the opening transaction before owner recovery.
pub(super) fn bind(
    transaction: &Transaction<'_>,
    directory: &Path,
    id: &str,
    expected: Option<&ProjectBinding>,
) -> Result<ProjectBinding> {
    schema::verify(transaction, id)?;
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
    pub items: Vec<ProjectBinding>,
    pub continuation: Option<String>,
    /// an allowed store could not be verified. do not infer a unique selection.
    pub unverified: bool,
}

impl Project {
    pub fn binding(&self) -> ProjectBinding {
        self.inner.binding.clone()
    }

    /// recheck the store at its current location, even for a long-lived handle.
    pub fn check_binding(&self, binding: &ProjectBinding) -> Result<()> {
        if self.inner.binding != *binding {
            return Err(Error::ForeignProject);
        }
        self.check_store(&inspect(self.directory(), self.id())?)
    }

    /// rotate the store identity after an offline restore, before admitting any
    /// clients. the operator must close other processes first. a restored copy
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

    /// list bindings verified under a reader lease. each later open still
    /// checks the selected store against the binding.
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
                    unverified: false,
                });
            }
            Ok(_) => return Err(Error::Invalid("expected a project directory".into())),
            Err(error) => return Err(error.into()),
        }
        // directory iteration has no stable order. keep only the smallest
        // eligible ids and one extra to determine whether a next page exists.
        let mut bindings = BTreeMap::new();
        let mut unverified = false;
        for entry in fs::read_dir(projects)? {
            let entry = entry?;
            let Ok(id) = entry.file_name().into_string() else {
                continue;
            };
            if validate_project_id(&id).is_err()
                || after.is_some_and(|last| id.as_str() <= last)
                || (bindings.len() > limit
                    && bindings
                        .last_key_value()
                        .is_some_and(|(last, _)| id >= *last))
                || !allowed(&id)
            {
                continue;
            }
            let Ok(binding) = Self::discover_binding(root.as_ref(), &id) else {
                if entry.file_type()?.is_dir()
                    && fs::symlink_metadata(entry.path().join("project.sqlite"))
                        .is_ok_and(|m| m.is_file())
                {
                    unverified = true;
                }
                continue;
            };
            bindings.insert(id, binding);
            if bindings.len() > limit + 1 {
                bindings.pop_last();
            }
        }
        let continuation = if bindings.len() > limit {
            bindings.pop_last();
            bindings.last_key_value().map(|(id, _)| id.clone())
        } else {
            None
        };
        Ok(ProjectPage {
            items: bindings.into_values().collect(),
            continuation,
            unverified,
        })
    }
}

fn inspect(directory: &Path, id: &str) -> Result<Connection> {
    let connection = open_reader(directory)?;
    schema::verify(&connection, id)?;
    Ok(connection)
}

pub(super) fn open_reader(directory: &Path) -> Result<Connection> {
    let database = directory.join("project.sqlite");
    if !fs::symlink_metadata(directory)?.is_dir() || !fs::symlink_metadata(&database)?.is_file() {
        return Err(Error::ForeignProject);
    }
    Ok(Connection::open_with_flags(
        &database,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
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
