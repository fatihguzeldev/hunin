//! Some Linux mounts give a newly created file a different locking domain
//! from ordinary opens of the same inode. Test disposable descriptors only.
//! Closing an extra descriptor on a real SQLite file can drop its POSIX locks.
use super::*;

#[cfg(not(target_os = "linux"))]
pub(super) fn check(_dir: &Path) -> Result<bool> {
    Ok(false)
}

#[cfg(target_os = "linux")]
pub(super) fn check(dir: &Path) -> Result<bool> {
    probe(dir).context("project requires reliable file locks. Use a writable local filesystem")
}

#[cfg(target_os = "linux")]
fn probe(dir: &Path) -> Result<bool> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let scratch = tempfile::Builder::new()
        .prefix(".hunin-lock-")
        .tempfile_in(dir)?;
    let created = scratch.as_file().metadata()?;
    let reopen = || -> Result<fs::File> {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(scratch.path())?;
        let actual = file.metadata()?;
        ensure!(
            actual.is_file() && (actual.dev(), actual.ino()) == (created.dev(), created.ino()),
            "lock probe file changed"
        );
        Ok(file)
    };
    verify(scratch.as_file(), &reopen()?, &reopen()?)
}

#[cfg(target_os = "linux")]
fn verify(created: &fs::File, first: &fs::File, other: &fs::File) -> Result<bool> {
    use std::os::fd::AsRawFd;
    first.try_lock()?;
    ensure!(
        matches!(other.try_lock(), Err(fs::TryLockError::WouldBlock)),
        "independent opens both acquired an exclusive lock"
    );
    let split = match created.try_lock() {
        Err(fs::TryLockError::WouldBlock) => false,
        Err(e) => return Err(e.into()),
        Ok(()) => true,
    };

    // SQLite takes process-owned POSIX byte locks. A second POSIX lock
    // within this process would succeed, so use a distinct Linux OFD owner
    // for the conflicting request on the reserved byte.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as _;
    lock.l_whence = libc::SEEK_SET as _;
    lock.l_start = 0x4000_0001;
    lock.l_len = 1;
    let set = |file: &fs::File, command| -> std::io::Result<()> {
        if unsafe { libc::fcntl(file.as_raw_fd(), command, &lock) } == -1 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    set(first, libc::F_SETLK)?;
    ensure!(
        matches!(set(other, libc::F_OFD_SETLK), Err(e)
            if matches!(e.raw_os_error(), Some(libc::EAGAIN | libc::EACCES))),
        "filesystem failed the SQLite byte lock check"
    );
    Ok(split)
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn a_second_exclusive_success_fails_before_any_project_write() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("untouched");
    fs::write(&path, "original")?;
    check(dir.path())?;
    assert_eq!(fs::read(&path)?, b"original");
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    let file = tempfile::tempfile_in(dir.path())?;
    // A duplicated descriptor deterministically reproduces the two
    // successful lock attempts seen on mounts without mutual exclusion.
    let error = verify(&file, &file, &file.try_clone()?).unwrap_err();
    assert!(error.to_string().contains("both acquired"));
    Ok(())
}
