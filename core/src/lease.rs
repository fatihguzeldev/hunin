use std::fs::{File, TryLockError};

/// a lock held for the lifetime of a single owner, independent of concurrent forks.
#[derive(Debug)]
pub(crate) struct FileLease {
    #[cfg_attr(not(unix), allow(dead_code))]
    file: File,
    #[cfg(unix)]
    pid: u32,
}

impl FileLease {
    pub(crate) fn shared(file: File) -> Result<Self, TryLockError> {
        file.try_lock_shared()?;
        Ok(Self::locked(file))
    }

    pub(crate) fn exclusive(file: File) -> Result<Self, TryLockError> {
        file.try_lock()?;
        Ok(Self::locked(file))
    }

    fn locked(file: File) -> Self {
        Self {
            file,
            #[cfg(unix)]
            pid: std::process::id(),
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn duplicate_descriptor(&self) -> File {
        self.file.try_clone().unwrap()
    }
}

#[cfg(unix)]
impl Drop for FileLease {
    fn drop(&mut self) {
        // a fork may still hold the open file description until exec. only
        // the process that acquired the lock can safely release it early.
        if self.pid == std::process::id() {
            let _ = self.file.unlock();
        }
    }
}
