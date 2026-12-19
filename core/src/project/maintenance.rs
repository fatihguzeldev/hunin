//! offline administration within a private data root. a lock outside the
//! removable directory serializes opens with maintenance across processes.
use super::{
    Error, Project, ProjectBinding, Result, ScratchArea, discovery, revision, storage,
    validate_project_id,
};
use crate::lease::FileLease;
use std::{
    fs::{self, File, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
};

enum Access {
    Reader,
    Writer,
    Offline,
}

fn gate(projects: &Path, id: &str, access: Access) -> Result<FileLease> {
    let path = projects.join(format!(".{id}.lock"));
    if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
        return Err(Error::ForeignProject);
    }
    let file = File::options()
        .read(true)
        .write(!matches!(access, Access::Reader))
        .create(matches!(access, Access::Writer))
        .truncate(false)
        .open(path)?;
    let locked = if matches!(access, Access::Offline) {
        FileLease::exclusive(file)
    } else {
        FileLease::shared(file)
    };
    match locked {
        Ok(lease) => Ok(lease),
        Err(TryLockError::WouldBlock) => Err(Error::Conflict("project is in use".into())),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

pub(super) fn writer_lease(projects: &Path, id: &str) -> Result<FileLease> {
    gate(projects, id, Access::Writer)
}

pub(super) fn reader_lease(projects: &Path, id: &str) -> Result<Option<FileLease>> {
    match gate(projects, id, Access::Reader) {
        // pre-lease stores remain readable without creating files. as for
        // migrations, stop legacy readers before the first writable open.
        Err(Error::Io(e)) if e.kind() == ErrorKind::NotFound => Ok(None),
        r => r.map(Some),
    }
}

struct Offline {
    path: PathBuf,
    _lock: FileLease,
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
        let lock = gate(&projects, id, Access::Offline)?;
        Ok(Self {
            path: projects.join(id),
            _lock: lock,
        })
    }

    fn check(&self, dir: &Path, binding: &ProjectBinding, expected: u64) -> Result<()> {
        let mut db = discovery::inspect(dir, binding.project_id())?;
        let tx = db.transaction()?;
        if tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?
            != super::schema::DATABASE_VERSION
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
    /// host-only. discard one reviewed, inactive capture area, including any
    /// unimported output. a changed inventory or new project revision requires review.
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

impl Offline {
    // outside the project id grammar. a new store may reuse the public name
    // without sharing the old store's retirement or deletion identity.
    fn retired(&self, binding: &ProjectBinding) -> Result<PathBuf> {
        let store = binding.store_id();
        if store.len() != 32 || !store.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::ForeignProject);
        }
        Ok(self
            .path
            .with_file_name(format!(".retired-{}-{store}", binding.project_id())))
    }
}

impl ProjectBinding {
    fn build_cache_name(&self) -> String {
        format!("build-cache-{}", self.store_id())
    }
}

impl Project {
    /// private compiler outputs follow the store through retirement and purge.
    /// keep a project lease while using the directory.
    pub fn build_cache_directory(&self) -> PathBuf {
        self.directory().join(self.binding().build_cache_name())
    }
}

fn check_contents(directory: &Path, binding: &ProjectBinding) -> Result<()> {
    let cache = binding.build_cache_name();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let kind = entry.file_type()?;
        let known = match name.to_str() {
            Some(n) if n == cache && kind.is_dir() => true,
            Some("tmp") if kind.is_dir() => fs::read_dir(entry.path())?.next().is_none(),
            Some("project.sqlite" | "project.sqlite-wal" | "project.sqlite-shm") => kind.is_file(),
            Some(n) if kind.is_file() => n
                .strip_prefix("control-owner-")
                .and_then(|x| x.strip_suffix(".lock"))
                .is_some_and(|x| x.parse::<u64>().is_ok()),
            _ => false,
        };
        if !known {
            return Err(Error::Conflict(
                "project contains scratch or unrecognized files".into(),
            ));
        }
    }
    Ok(())
}

impl Project {
    /// host administration only. atomically remove a reviewed project from discovery.
    /// no implicit cleanup, cancellation, in-place pruning or restore.
    pub fn retire(root: impl AsRef<Path>, binding: &ProjectBinding, expected: u64) -> Result<()> {
        let offline = Offline::acquire(root.as_ref(), binding)?;
        let retired = offline.retired(binding)?;
        if retired.try_exists()? {
            return offline.check(&retired, binding, expected);
        }
        offline.check(&offline.path, binding, expected)?;
        check_contents(&offline.path, binding)?;
        fs::rename(&offline.path, retired)?;
        Ok(())
    }

    /// separately authorized, irreversible purge of the retired store only.
    /// a retry never follows a replacement at the project's former path.
    pub fn purge_retired(
        root: impl AsRef<Path>,
        binding: &ProjectBinding,
        expected: u64,
    ) -> Result<()> {
        let offline = Offline::acquire(root.as_ref(), binding)?;
        let retired = offline.retired(binding)?;
        match fs::symlink_metadata(&retired) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(Error::NotFound("retired project".into()));
            }
            Ok(m) if m.is_dir() => (),
            _ => return Err(Error::ForeignProject),
        }
        offline.check(&retired, binding, expected)?;
        check_contents(&retired, binding)?;
        fs::remove_dir_all(retired)?;
        Ok(())
    }
}

#[test]
fn a_duplicate_descriptor_does_not_extend_a_reader_lease() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::create(root.path(), "p").unwrap();
    let binding = project.binding();
    let reader = Project::open_read_only(root.path(), &binding).unwrap();
    let duplicate = reader.inner._lease.as_ref().unwrap().duplicate_descriptor();
    drop(reader);
    assert!(matches!(
        Project::retire(root.path(), &binding, 0),
        Err(Error::Conflict(_))
    ));
    drop(project);
    Project::retire(root.path(), &binding, 0).unwrap();
    drop(duplicate);
}

#[test]
fn a_refused_creation_does_not_reserve_a_retired_name() {
    let root = tempfile::tempdir().unwrap();
    let binding = Project::create_new(root.path(), "p").unwrap().binding();
    Project::retire(root.path(), &binding, 0).unwrap();
    let maintenance = Offline::acquire(root.path(), &binding).unwrap();
    assert!(matches!(
        Project::create_new(root.path(), "p"),
        Err(Error::Conflict(_))
    ));
    assert!(!maintenance.path.exists());
    drop(maintenance);
    let fresh = Project::create_new(root.path(), "p").unwrap();
    assert_ne!(fresh.binding(), binding);
}

#[test]
fn compiler_outputs_retire_with_their_store_only() {
    let root = tempfile::tempdir().unwrap();
    let p = Project::create(root.path(), "app").unwrap();
    let binding = p.binding();
    let dir = p.build_cache_directory();
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("helper"), "abc").unwrap();
    let report = p.storage_report().unwrap();
    assert_eq!(report.build_cache_bytes, Some(3));
    assert!(report.scratch.is_empty());
    let unknown = p.directory().join("build-cache-unknown");
    fs::create_dir(&unknown).unwrap();
    drop(p);
    assert!(Project::retire(root.path(), &binding, 0).is_err());
    fs::remove_dir(&unknown).unwrap();
    Project::retire(root.path(), &binding, 0).unwrap();
    let replacement = Project::create(root.path(), "app").unwrap();
    assert_ne!(replacement.build_cache_directory(), dir);
    assert_eq!(
        replacement.storage_report().unwrap().build_cache_bytes,
        Some(0)
    );
    drop(replacement);
    Project::purge_retired(root.path(), &binding, 0).unwrap();
}
