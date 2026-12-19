//! admission for independent cli, mcp and detached processes. locks expire with
//! their owner. grants coordinate work, they do not predict external profiler rss.
use hunin_platforms::capacity::{memory_bytes, volume_bytes};
use std::{
    fs::{self, File, TryLockError},
    io,
    path::Path,
};

const MIB: u64 = 1 << 20;
const SLOT: u64 = 128;
pub(crate) struct Grant {
    slots: Vec<File>,
}

fn setting(name: &str, default: u64) -> io::Result<u64> {
    match std::env::var(name) {
        Ok(s) => s
            .parse::<u64>()
            .ok()
            .filter(|n| *n >= SLOT && *n <= 65536)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{name} must be 128..65536 MiB"),
                )
            }),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(e) => Err(io::Error::new(io::ErrorKind::InvalidInput, e)),
    }
}
impl Grant {
    pub fn acquire() -> io::Result<Self> {
        let pool = setting(
            "HUNIN_MEMORY_MIB",
            memory_bytes().map_or(512, |n| (n / MIB / 8).min(2048)),
        )?;
        let job = setting("HUNIN_JOB_MEMORY_MIB", 512)?.min(1024);
        let dir = std::env::home_dir()
            .ok_or_else(|| io::Error::other("no user directory for profile admission"))?
            .join(".hunin")
            .join("capacity");
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(&dir)?;
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err(io::Error::other("invalid capacity directory"));
        }
        // short parallel operations often release their slots before the next
        // scheduling tick. wait outside any project transaction.
        let start = std::time::Instant::now();
        loop {
            match Self::reserve(&dir, pool, job) {
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        && pool >= SLOT
                        && start.elapsed() < std::time::Duration::from_secs(5) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                result => return result,
            }
        }
    }
    fn reserve(dir: &Path, pool: u64, job: u64) -> io::Result<Self> {
        let mut slots = Vec::new();
        for id in 0..pool / SLOT {
            let path = dir.join(format!("{id}.lock"));
            if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
                return Err(io::Error::other("invalid capacity slot"));
            }
            let file = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
            match file.try_lock() {
                Ok(()) => slots.push(file),
                Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Error(e)) => return Err(e),
            }
            if slots.len() as u64 >= job / SLOT {
                break;
            }
        }
        if slots.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "profile memory pool busy or below 128 MiB. wait for another job or adjust HUNIN_MEMORY_MIB",
            ));
        }
        Ok(Self { slots })
    }
    pub fn mib(&self) -> u64 {
        self.slots.len() as u64 * SLOT
    }
}

pub(crate) fn check_space(path: &Path) -> io::Result<()> {
    let (free, capacity) = volume_bytes(path)?;
    let floor = (capacity / 50).clamp(1024 * MIB, 8192 * MIB);
    if free < floor {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            format!("profile storage below {} MiB reserve", floor / MIB),
        ));
    }
    Ok(())
}

#[test]
fn concurrent_owners_cannot_spend_the_same_grant() {
    let d = tempfile::tempdir().unwrap();
    let reserve = || Grant::reserve(d.path(), 640, 512);
    let a = reserve().unwrap();
    let b = reserve().unwrap();
    assert_eq!((a.mib(), b.mib()), (512, 128));
    assert!(reserve().is_err());
    drop(a);
    assert_eq!(reserve().unwrap().mib(), 512);
}
