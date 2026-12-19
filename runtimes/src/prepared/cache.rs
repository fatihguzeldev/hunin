use hunin_core::project::Project;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// an explicit session owns a temporary cache. project captures keep a store
/// lease so a different worker can reuse the same compiler outputs.
#[derive(Default)]
pub struct BuildCache {
    project: Option<Project>,
    session: OnceLock<Option<tempfile::TempDir>>,
    pub(super) jfr: std::sync::Mutex<Option<super::java::JfrHelper>>,
}

fn directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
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

    pub(super) fn root(&self) -> Option<PathBuf> {
        if let Some(project) = &self.project {
            let path = project.build_cache_directory();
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

#[cfg(test)]
mod tests {
    use super::*;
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
        std::os::unix::fs::symlink(outside.path(), project.build_cache_directory()).unwrap();
        assert!(cache.go_cache().is_none());
        assert!(fs::read_dir(outside.path()).unwrap().next().is_none());
    }
}
