use hunin_core::project::Project;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

/// an explicit session owns a temporary cache. project captures keep a store
/// lease so a different worker can reuse the same compiler outputs.
#[derive(Default)]
pub struct BuildCache {
    pub(super) project: Option<Project>,
    stop: Option<Arc<AtomicBool>>,
    session: OnceLock<Option<tempfile::TempDir>>,
}

pub(super) fn directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(path);
    match created {
        Ok(()) => Ok(()),
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists && fs::symlink_metadata(path)?.is_dir() =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

impl BuildCache {
    pub fn for_project(project: &Project) -> Self {
        Self {
            project: Some(project.clone()),
            ..Self::default()
        }
    }

    pub fn with_stop(mut self, stop: Option<Arc<AtomicBool>>) -> Self {
        self.stop = stop;
        self
    }

    pub(crate) fn stop(&self) -> Option<&AtomicBool> {
        self.stop.as_deref()
    }

    pub(super) fn root(&self) -> Option<PathBuf> {
        if let Some(project) = &self.project {
            let path = project.build_cache_directory();
            directory(path.parent()?).ok()?;
            directory(&path).ok()?;
            Some(path)
        } else {
            let dir = self
                .session
                .get_or_init(|| {
                    tempfile::Builder::new()
                        .prefix("hunin-build-")
                        .tempdir()
                        .ok()
                })
                .as_ref()?;
            fs::symlink_metadata(dir.path())
                .ok()?
                .is_dir()
                .then(|| dir.path().to_owned())
        }
    }

    pub(super) fn go_cache(&self) -> Option<PathBuf> {
        let path = self.root()?.join("go");
        directory(&path).ok()?;
        Some(path)
    }
}

pub(crate) fn check_cancelled(cache: Option<&BuildCache>) -> crate::Result<()> {
    if cache
        .and_then(BuildCache::stop)
        .is_some_and(|s| s.load(Ordering::Acquire))
    {
        return Err(crate::Error("owner cancelled preparation".into()));
    }
    Ok(())
}

// one replaceable entry per helper. a busy or unreadable cache costs a
// private compilation, never a wait on another measurement.
pub(crate) fn helper(
    cache: Option<&BuildCache>,
    name: &str,
    key: [u8; 32],
    output: &Path,
    build: impl FnOnce() -> crate::Result<()>,
) -> crate::Result<()> {
    check_cancelled(cache)?;
    let Some(slot) = cache.and_then(|c| Slot::open(c, name)) else {
        return build();
    };
    if slot.restore(&key, output).is_ok() {
        return Ok(());
    }
    build()?;
    check_cancelled(cache)?;
    let _ = slot.publish(&key, output);
    Ok(())
}

// keep a bounded set per compiler so alternating baselines and candidates can
// both hit. the slot lock covers validation and publication, never execution.
pub(crate) fn workload(
    cache: Option<&BuildCache>,
    name: &str,
    key: [u8; 32],
    output: &Path,
    build: impl FnOnce() -> crate::Result<()>,
) -> crate::Result<&'static str> {
    check_cancelled(cache)?;
    let Some(store) = cache else {
        build()?;
        return Ok("bypass");
    };
    let mut victim = None;
    for i in 0..8 {
        let Some(slot) = Slot::open(store, &format!("{name}-{i}")) else {
            continue;
        };
        if slot.restore(&key, output).is_ok() {
            return Ok("hit");
        }
        let age = fs::symlink_metadata(slot.path.join("stamp"))
            .and_then(|m| m.modified())
            .ok();
        if victim.as_ref().is_none_or(|(old, _)| age < *old) {
            victim = Some((age, slot));
        }
    }
    build()?;
    check_cancelled(cache)?;
    Ok(
        if victim.is_some_and(|(_, slot)| slot.publish(&key, output).is_ok()) {
            "miss"
        } else {
            "bypass"
        },
    )
}

pub(super) struct Slot {
    pub(super) path: PathBuf,
    _lock: fs::File,
}
impl Slot {
    pub(super) fn open(cache: &BuildCache, name: &str) -> Option<Self> {
        let path = cache.root()?.join(name);
        directory(&path).ok()?;
        let file = path.join("lock");
        let lock = match fs::File::create_new(&file) {
            Ok(f) => f,
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    && fs::symlink_metadata(&file).ok()?.is_file() =>
            {
                fs::File::options()
                    .read(true)
                    .write(true)
                    .open(&file)
                    .ok()?
            }
            Err(_) => return None,
        };
        lock.try_lock().ok()?;
        Some(Self { path, _lock: lock })
    }

    fn restore(&self, key: &[u8; 32], output: &Path) -> io::Result<()> {
        let stamp = crate::artifact::bounded_file(&self.path.join("stamp"), 64)
            .map_err(io::Error::other)?;
        if stamp.len() != 64 || !stamp.starts_with(key) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let stage = tempfile::tempdir_in(output.parent().unwrap())?;
        let files = stage.path().join("files");
        if snapshot(&self.path.join("files"), &files)?[..] != stamp[32..] {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::rename(files, output)
    }

    fn publish(&self, key: &[u8; 32], output: &Path) -> io::Result<()> {
        use std::io::Write;
        let stamp = self.path.join("stamp");
        let files = self.path.join("files");
        // publish the stamp last. a crash leaves a miss, never a partial hit.
        if stamp.try_exists()? {
            fs::remove_file(&stamp)?
        }
        if files.try_exists()? {
            fs::remove_dir_all(&files)?
        }
        let digest = snapshot(output, &files)?;
        let mut file = fs::File::create_new(stamp)?;
        file.write_all(key)?;
        file.write_all(&digest)
    }
}

// hash the copied bytes and their relative names. no links or shared writable
// files between the compiler cache and the process that runs user code.
fn snapshot(from: &Path, to: &Path) -> io::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let mut hash = Sha256::new();
    let mut remaining = 64 * 1024 * 1024;
    let mut pending = vec![PathBuf::new()];
    let mut entries = 0;
    while let Some(rel) = pending.pop() {
        let src = from.join(&rel);
        let dst = to.join(&rel);
        let meta = fs::symlink_metadata(&src)?;
        let name = rel.as_os_str().as_encoded_bytes();
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name);
        if meta.is_dir() {
            hash.update([0]);
            fs::create_dir(dst)?;
            let start = pending.len();
            for entry in fs::read_dir(src)? {
                entries += 1;
                if entries > 512 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                pending.push(rel.join(entry?.file_name()));
            }
            pending[start..].sort_unstable();
        } else {
            let bytes = crate::artifact::bounded_file(&src, remaining).map_err(io::Error::other)?;
            remaining -= bytes.len();
            hash.update([1]);
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(&bytes);
            fs::File::create_new(dst)?.write_all(&bytes)?;
        }
    }
    Ok(hash.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workloads_restore_private_copies_and_never_wait_for_a_busy_cache() {
        let cache = BuildCache::default();
        let restore = |key, expected| {
            let dir = tempfile::tempdir().unwrap();
            let out = dir.path().join("bin");
            let status = workload(Some(&cache), "test", [key; 32], &out, || {
                fs::create_dir(&out).unwrap();
                fs::write(out.join("file"), [key]).unwrap();
                Ok(())
            })
            .unwrap();
            assert_eq!(status, expected);
            assert_eq!(fs::read(out.join("file")).unwrap(), [key]);
            fs::write(out.join("file"), "modified").unwrap();
        };
        restore(1, "miss");
        restore(2, "miss");
        restore(1, "hit");
        fs::write(cache.root().unwrap().join("test-0/files/file"), "damaged").unwrap();
        restore(1, "miss");
        restore(1, "hit");
        let locks: Vec<_> = (0..8)
            .map(|i| Slot::open(&cache, &format!("test-{i}")).unwrap())
            .collect();
        restore(2, "bypass");
        drop(locks);
        restore(2, "hit");
    }

    #[test]
    fn cancelled_build_cannot_publish_a_workload() {
        let stop = Arc::new(AtomicBool::new(false));
        let cache = BuildCache::default().with_stop(Some(stop.clone()));
        let dir = tempfile::tempdir().unwrap();
        assert!(
            workload(Some(&cache), "test", [1; 32], dir.path(), || {
                stop.store(true, Ordering::Release);
                Ok(())
            })
            .is_err()
        );
        assert!(!cache.root().unwrap().join("test-0/stamp").exists());
    }

    #[test]
    fn session_cache_is_private_and_temporary() {
        let first = BuildCache::default();
        let second = BuildCache::default();
        let path = first.go_cache().unwrap();
        std::thread::scope(|s| {
            s.spawn(|| assert_eq!(first.go_cache().unwrap(), path));
        });
        let other = second.go_cache().unwrap();
        assert_ne!(path, other);
        drop(first);
        assert!(!path.exists());
        assert!(other.is_dir());
        fs::remove_dir(&other).unwrap();
        fs::write(other, b"occupied").unwrap();
        assert!(second.go_cache().is_none());
    }
    #[test]
    fn reopened_stores_share_only_their_own_cache() {
        let root = tempfile::tempdir().unwrap();
        let cache = |name| BuildCache::for_project(&Project::create(root.path(), name).unwrap());
        let first = cache("first");
        let path = first.go_cache().unwrap();
        assert_ne!(cache("other").go_cache().unwrap(), path);
        drop(first);
        assert_eq!(cache("first").go_cache().unwrap(), path);
    }
    #[cfg(unix)]
    #[test]
    fn cache_never_follows_a_replaced_directory() {
        let root = tempfile::tempdir().unwrap();
        let project = Project::create(root.path(), "p").unwrap();
        let cache = BuildCache::for_project(&project);
        let outside = tempfile::tempdir().unwrap();
        let path = project.build_cache_directory();
        for link in [path.parent().unwrap(), path.as_path()] {
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(outside.path(), link).unwrap();
            assert!(cache.go_cache().is_none());
            assert!(fs::read_dir(outside.path()).unwrap().next().is_none());
            fs::remove_file(link).unwrap();
        }
    }

    #[test]
    fn helper_hits_are_isolated_and_bad_entries_are_rebuilt() {
        let cache = BuildCache::default();
        let copies = tempfile::tempdir().unwrap();
        let restore = |n: &str, k: u8, expect_build: bool| {
            let path = copies.path().join(n);
            let mut built = false;
            helper(Some(&cache), "jfr", [k; 32], &path, || {
                built = true;
                fs::create_dir_all(path.join("bin")).unwrap();
                fs::write(path.join("bin/file"), [k]).unwrap();
                Ok(())
            })
            .unwrap();
            assert_eq!(built, expect_build);
            assert_eq!(fs::read(path.join("bin/file")).unwrap(), [k]);
            fs::write(path.join("bin/file"), "changed").unwrap();
        };
        restore("first", 1, true);
        restore("same", 1, false);
        restore("changed", 2, true);
        let slot = cache.root().unwrap().join("jfr");
        fs::write(slot.join("files/bin/file"), "bad").unwrap();
        restore("corrupt", 2, true);
        fs::remove_file(slot.join("stamp")).unwrap();
        restore("interrupted", 2, true);
        let lock = Slot::open(&cache, "jfr").unwrap();
        restore("busy", 3, true);
        drop(lock);
        restore("after", 2, false);
    }
}
