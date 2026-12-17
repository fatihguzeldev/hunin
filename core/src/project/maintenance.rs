//! Offline administration within a private data root. A lock outside the
//! removable directory serializes opens with maintenance across processes.
use super::{
    Error, Project, ProjectBinding, Result, ScratchArea, discovery, revision, storage,
    validate_project_id,
};
use std::{
    fs::{self, File, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
};

fn gate(projects: &Path, id: &str, create: bool, exclusive: bool) -> Result<File> {
    let path = projects.join(format!(".{id}.lock"));
    if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
        return Err(Error::ForeignProject);
    }
    let file = File::options()
        .read(true)
        .write(create || exclusive)
        .create(create)
        .truncate(false)
        .open(path)?;
    let locked = if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    match locked {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Error::Conflict("project is in use".into())),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

pub(super) fn lease(projects: &Path, id: &str, read_only: bool) -> Result<Option<File>> {
    match gate(projects, id, !read_only, false) {
        // Pre-lease stores remain readable without creating files. As for
        // migrations, stop legacy readers before the first writable open.
        Err(Error::Io(e)) if read_only && e.kind() == ErrorKind::NotFound => Ok(None),
        r => r.map(Some),
    }
}

struct Offline {
    path: PathBuf,
    _lock: File,
}

impl Offline {
    fn acquire(root: &Path, binding: &ProjectBinding) -> Result<Self> {
        let id = binding.project_id();
        validate_project_id(id)?;
        let projects = root.join("projects");
        if !fs::symlink_metadata(&projects)?.is_dir() {
            return Err(Error::ForeignProject);
        }
        let projects = projects.canonicalize()?;
        let lock = gate(&projects, id, false, true)?;
        Ok(Self {
            path: projects.join(id),
            _lock: lock,
        })
    }

    fn check(&self, dir: &Path, binding: &ProjectBinding, expected: u64) -> Result<()> {
        let mut db = discovery::inspect(dir, binding.project_id())?;
        let tx = db.transaction()?;
        if tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?
            != super::DATABASE_VERSION
        {
            return Err(Error::Invalid("migrate before maintenance".into()));
        }
        discovery::bind(&tx, &self.path, binding.project_id(), Some(binding))?;
        if revision(&tx)? != expected {
            return Err(Error::Conflict("storage review is stale".into()));
        }
        let busy: bool = tx.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM control_owners)
                OR EXISTS(SELECT 1 FROM sources WHERE closed=0)
                OR EXISTS(SELECT 1 FROM control_requests WHERE {})",
                storage::UNRESOLVED
            ),
            [],
            |r| r.get(0),
        )?;
        if busy {
            return Err(Error::Conflict(
                "resolve live work, open sources and pending cleanup first".into(),
            ));
        }
        Ok(())
    }
}

impl Project {
    /// Host-only. Discard one reviewed, inactive capture area, including any
    /// unimported output. A changed inventory or new project revision requires review.
    pub fn discard_scratch(
        root: impl AsRef<Path>,
        binding: &ProjectBinding,
        expected: u64,
        area: &ScratchArea,
    ) -> Result<()> {
        let offline = Offline::acquire(root.as_ref(), binding)?;
        offline.check(&offline.path, binding, expected)?;
        if !area.name.starts_with("capture-") || !storage::scratch(&offline.path)?.contains(area) {
            return Err(Error::Conflict("unknown or changed capture area".into()));
        }
        fs::remove_dir_all(offline.path.join("tmp").join(&area.name))?;
        Ok(())
    }
}
