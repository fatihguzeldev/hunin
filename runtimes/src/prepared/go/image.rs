use super::{BINARY, BuildCache, cache::Slot};
use crate::artifact::{bounded_file, open_regular};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

const MAX_IMAGES: usize = 8;
const MAX_BYTES: usize = 64 * 1024 * 1024;

pub(super) struct Images {
    src: tempfile::TempDir,
    key: [u8; 32],
    slot: Slot,
}

impl Images {
    pub(super) fn open(store: &BuildCache, compiler: &Path, source: &[u8]) -> Option<Self> {
        let slot = Slot::open(store, "go-exec")?;
        // stable input paths let go validate its own action ids across captures.
        let src = staging(&slot.path, "src").ok()?;
        fs::write(src.path().join("hunin.go"), crate::helpers::GO).ok()?;
        fs::write(src.path().join("workload.go"), source).ok()?;
        let mut key = Sha256::new();
        key.update(Sha256::digest(source));
        key.update(Sha256::digest(crate::helpers::GO));
        key.update(Sha256::digest(bounded_file(compiler, MAX_BYTES).ok()?));
        key.update(compiler.as_os_str().as_encoded_bytes());
        Some(Self {
            src,
            key: key.finalize().into(),
            slot,
        })
    }

    pub(super) fn sources(&self) -> &Path {
        self.src.path()
    }

    // go may touch or replace -o even on a cache hit. give it a private copy
    // and let it recheck the complete dependency graph, toolchain and flags.
    pub(super) fn seed(&self, output: &Path) -> io::Result<()> {
        let Some(entries) = self.entries() else {
            return Ok(());
        };
        for path in entries {
            if let Some(bytes) = self.verified(&path) {
                return write_binary(output, &bytes);
            }
        }
        Ok(())
    }

    fn entries(&self) -> Option<Vec<PathBuf>> {
        let mut entries = vec![];
        for entry in fs::read_dir(&self.slot.path).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let name = name.as_encoded_bytes();
            if name.len() == 64 && name.iter().all(u8::is_ascii_hexdigit) {
                if !entry.file_type().ok()?.is_dir() || entries.len() == MAX_IMAGES {
                    return None;
                }
                entries.push(entry.path());
            }
        }
        entries.sort_by_key(|p| fs::symlink_metadata(p).and_then(|m| m.modified()).ok());
        entries.reverse();
        Some(entries)
    }

    fn path(&self, bytes: &[u8]) -> PathBuf {
        let hash = Sha256::new()
            .chain_update(self.key)
            .chain_update(bytes)
            .finalize();
        self.slot.path.join(format!("{hash:x}"))
    }

    fn verified(&self, path: &Path) -> Option<Vec<u8>> {
        if bounded_file(&path.join("stamp"), 32).ok()? != self.key {
            return None;
        }
        let binary = path.join(BINARY);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::symlink_metadata(&binary).ok()?.permissions().mode() & 0o777 != 0o500 {
                return None;
            }
        }
        let bytes = bounded_file(&binary, MAX_BYTES).ok()?;
        (self.path(&bytes) == path).then_some(bytes)
    }

    pub(super) fn publish(self, output: &Path) -> Option<(PathBuf, File, &'static str)> {
        let bytes = bounded_file(output, MAX_BYTES).ok()?;
        let path = self.path(&bytes);
        let entries = self.entries()?;
        let status = if entries.contains(&path) && self.verified(&path).is_some() {
            "hit"
        } else {
            let stage = staging(&self.slot.path, "stage").ok()?;
            write_binary(&stage.path().join(BINARY), &bytes).ok()?;
            fs::write(stage.path().join("stamp"), self.key).ok()?;
            if entries.contains(&path) {
                evict(&path)?;
            } else if entries.len() == MAX_IMAGES {
                entries.iter().rev().find_map(|p| evict(p))?;
            }
            fs::rename(stage.path(), &path).ok()?;
            "miss"
        };
        let lease = open_regular(&path.join("stamp")).ok()?;
        lease.try_lock_shared().ok()?;
        Some((path.join(BINARY), lease, status))
    }
}

fn evict(path: &Path) -> Option<()> {
    // the slot lock prevents another worker from acquiring a new lease
    // between this check and removal. close before deleting on windows.
    let lease = open_regular(&path.join("stamp")).ok()?;
    lease.try_lock().ok()?;
    drop(lease);
    fs::remove_dir_all(path).ok()
}

fn staging(parent: &Path, name: &str) -> io::Result<tempfile::TempDir> {
    // a killed compiler may have left its private staging directory behind.
    if parent.join(name).try_exists()? {
        fs::remove_dir_all(parent.join(name))?;
    }
    tempfile::Builder::new()
        .prefix(name)
        .rand_bytes(0)
        .tempdir_in(parent)
}

fn write_binary(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = File::options();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o500);
    }
    options.open(path)?.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hunin_core::project::Project;

    #[test]
    fn active_images_survive_eviction_and_repair() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project::create(dir.path(), "go").unwrap();
        let cache = BuildCache::for_project(&project);
        let tool = dir.path().join("tool");
        let output = dir.path().join(BINARY);
        fs::write(&tool, "tool").unwrap();
        let publish = |id: u8| {
            fs::write(&output, [id]).unwrap();
            Images::open(&cache, &tool, &[id]).unwrap().publish(&output)
        };
        let mut pins: Vec<_> = (0..MAX_IMAGES as u8).map(|i| publish(i).unwrap()).collect();
        assert!(publish(10).is_none());
        let (old, lease, _) = pins.pop().unwrap();
        drop(lease);
        assert_eq!(publish(10).unwrap().2, "miss");
        assert!(!old.exists());
        for (index, (path, _, _)) in pins.iter().enumerate() {
            assert_eq!(fs::read(path).unwrap(), [index as u8]);
            assert_eq!(publish(index as u8).unwrap().2, "hit");
        }
        fs::remove_file(&pins[0].0).unwrap();
        assert!(publish(0).is_none());
        drop(pins);
        assert_eq!(publish(0).unwrap().2, "miss");
    }
}
