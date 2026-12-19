use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use rusqlite::{Connection, OpenFlags};

use crate::lease::FileLease;

use super::{
    Error, Inner, Project, ProjectBinding, Result, discovery, maintenance, schema,
    validate_project_id,
};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum OpenMode {
    Existing,
    Create,
    New,
}

impl Project {
    /// reopen an existing selection without creating a missing project.
    pub fn open_bound(root: impl AsRef<Path>, binding: &ProjectBinding) -> Result<Self> {
        Self::load(
            root.as_ref(),
            binding.project_id(),
            OpenMode::Existing,
            Some(binding),
        )
    }

    /// a projection worker writes derived data without recovering owners
    /// or borrowing a foreground writer's control session.
    pub(crate) fn open_for_index(directory: &Path, binding: &ProjectBinding) -> Result<Self> {
        let root = directory
            .parent()
            .and_then(Path::parent)
            .ok_or(Error::ForeignProject)?;
        let id = binding.project_id();
        let (directory, lease) = OpenMode::Existing.admit_writer(root, id)?;
        let mut connection = Connection::open_with_flags(
            directory.join("project.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        // the background worker retries contention within its own drain budget.
        connection.busy_timeout(Duration::from_millis(100))?;
        let tx = connection.transaction()?;
        let selected = discovery::bind(&tx, &directory, id, Some(binding))?;
        tx.commit()?;
        schema::configure(&connection)?;
        Ok(Self::from_store(selected, directory, connection, lease))
    }

    pub fn create(data_root: impl AsRef<Path>, id: &str) -> Result<Self> {
        Self::load(data_root.as_ref(), id, OpenMode::Create, None)
    }

    /// explicit project creation cannot implicitly adopt an existing store.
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
        let (directory, lease) = mode.admit_writer(root, id)?;
        let database = directory.join("project.sqlite");
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | if mode != OpenMode::Existing {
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
        let project = Self::from_store(binding, directory, connection, lease);
        project.recover_interrupted()?;
        Ok(project)
    }

    /// resolve a host-authorized project id without recovery or writes.
    /// a later operation must still present this binding to open_bound/open_read_only.
    pub fn discover_binding(root: impl AsRef<Path>, id: &str) -> Result<ProjectBinding> {
        Ok(Self::load_reader(root.as_ref(), id, None, None)?.binding())
    }

    /// open only an existing, current store. never recover owners or allocate scratch.
    pub fn open_read_only(root: impl AsRef<Path>, binding: &ProjectBinding) -> Result<Self> {
        Self::load_reader(root.as_ref(), binding.project_id(), Some(binding), None)
    }

    /// leave contention to a caller that shares one deadline across stores.
    pub fn try_open_read_only(root: impl AsRef<Path>, binding: &ProjectBinding) -> Result<Self> {
        Self::load_reader(
            root.as_ref(),
            binding.project_id(),
            Some(binding),
            Some(Duration::ZERO),
        )
    }

    fn load_reader(
        root: &Path,
        id: &str,
        expected: Option<&ProjectBinding>,
        timeout: Option<Duration>,
    ) -> Result<Self> {
        validate_project_id(id)?;
        let projects = root.join("projects");
        if !fs::symlink_metadata(&projects)?.is_dir() {
            return Err(Error::ForeignProject);
        }
        let lease = maintenance::reader_lease(&projects, id)?;
        let directory = projects.join(id);
        let mut connection = discovery::open_reader(&directory)?;
        if let Some(timeout) = timeout {
            connection.busy_timeout(timeout)?;
        }
        let directory = fs::canonicalize(directory)?;
        let tx = connection.transaction()?;
        let selected = discovery::bind(&tx, &directory, id, expected)?;
        tx.commit()?;
        Ok(Self::from_store(selected, directory, connection, lease))
    }

    fn from_store(
        binding: ProjectBinding,
        directory: PathBuf,
        connection: Connection,
        lease: FileLease,
    ) -> Self {
        Self {
            publications: None,
            inner: Arc::new(Inner {
                binding,
                directory,
                connection: Mutex::new(connection),
                owner: Default::default(),
                _lease: lease,
            }),
        }
    }
}

impl OpenMode {
    fn admit_writer(self, root: &Path, id: &str) -> Result<(PathBuf, FileLease)> {
        let projects = if root.is_absolute() {
            root.join("projects")
        } else {
            std::env::current_dir()?.join(root).join("projects")
        };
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
        let create = self != OpenMode::Existing;
        if create {
            fs::create_dir_all(&projects)?;
        } else if !database.is_file() {
            return Err(Error::NotFound(format!("project {id}")));
        }
        let lease = maintenance::writer_lease(&projects, id)?;
        if create {
            match fs::create_dir(&directory) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if self == OpenMode::New {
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
        Ok((directory, lease))
    }
}
