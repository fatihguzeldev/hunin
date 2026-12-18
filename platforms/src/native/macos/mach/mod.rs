//! cooperative launch only. the helper runs before main, transfers no data on
//! application streams, and has no attach or arbitrary pid entry point.
mod sample;
use crate::process::{Error, ErrorKind, Result};
use mach2::{
    mach_port::{mach_port_deallocate, mach_port_mod_refs},
    port::MACH_PORT_RIGHT_RECEIVE,
    traps::mach_task_self,
};
pub(in crate::native) use sample::Program;
use sha2::{Digest, Sha256};
use std::{
    ffi::{CString, c_void},
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libhunin_launch.dylib"));
const NAME: &str = "libhunin_launch.dylib";

unsafe extern "C" {
    fn hunin_listen(name: *const libc::c_char) -> u32;
    fn hunin_accept(
        server: u32,
        child: i32,
        budget: u32,
        stop: *const c_void,
        cancelled: unsafe extern "C" fn(*const c_void) -> bool,
        base: *mut u64,
        uuid: *mut u8,
        task: *mut u32,
    ) -> i32;
}

unsafe extern "C" fn cancelled(stop: *const c_void) -> bool {
    // safety: hunin_accept calls back synchronously with the supplied borrow.
    unsafe { stop.cast::<AtomicBool>().as_ref() }.is_some_and(|flag| flag.load(Ordering::Acquire))
}

fn verified(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() != HELPER.len() as u64 || meta.mode() & 0o022 != 0 {
        return Err(Error::invalid("invalid installed Mach helper"));
    }
    let mut contents = Vec::with_capacity(HELPER.len());
    fs::File::open(path)?
        .take(HELPER.len() as u64 + 1)
        .read_to_end(&mut contents)?;
    if contents != HELPER {
        return Err(Error::invalid("Mach helper version mismatch"));
    }
    Ok(())
}

// a packaged installation may provide the exact helper. single-file installs
// publish it once per build, atomically, outside any workload directory.
fn installed() -> Result<PathBuf> {
    let bundled = std::env::current_exe()?.with_file_name("lib").join(NAME);
    if bundled.try_exists()? {
        verified(&bundled)?;
        return Ok(bundled);
    }
    let cache = std::env::home_dir()
        .filter(|p| p.is_absolute())
        .ok_or_else(|| Error::invalid("no user cache directory"))?
        .join("Library/Caches/hunin");
    cached(&cache)
}
fn cached(cache: &Path) -> Result<PathBuf> {
    let dir = cache.join(format!("{:x}", Sha256::digest(HELPER)));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    for parent in [cache, dir.as_path()] {
        let meta = fs::symlink_metadata(parent)?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
            return Err(Error::invalid("unsafe Mach helper cache"));
        }
    }
    let path = dir.join(NAME);
    if !path.try_exists()? {
        let mut f = tempfile::NamedTempFile::new_in(&dir)?;
        f.write_all(HELPER)?;
        f.as_file()
            .set_permissions(fs::Permissions::from_mode(0o500))?;
        if let Err(e) = f.persist_noclobber(&path)
            && e.error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(e.error.into());
        }
    }
    verified(&path)?;
    Ok(path)
}

pub(in crate::native) struct Launch(u32);
pub(in crate::native) struct Task {
    port: u32,
    base: u64,
    uuid: [u8; 16],
}
impl Launch {
    pub(in crate::native) fn prepare(command: &mut Command) -> Result<Self> {
        for key in ["DYLD_INSERT_LIBRARIES", "DYLD_HUNIN_LAUNCH"] {
            if std::env::var_os(key).is_some()
                || command.get_envs().any(|(k, v)| k == key && v.is_some())
            {
                return Err(Error::invalid("existing launch helper environment"));
            }
        }
        let helper = installed()?;
        if helper.as_os_str().as_encoded_bytes().contains(&b':') {
            return Err(Error::invalid("unsupported Mach helper path"));
        }
        let id =
            hunin_core::project::Project::new_id().map_err(|e| Error::invalid(e.to_string()))?;
        let service = format!("hunin.{id}");
        let name = CString::new(service.as_str()).unwrap();
        // safety: nul-terminated service name, fresh receive right per launch.
        let port = unsafe { hunin_listen(name.as_ptr()) };
        if port == 0 {
            return Err(Error::new(
                ErrorKind::CollectorFailure,
                "Mach launch channel unavailable",
            ));
        }
        command
            .env("DYLD_INSERT_LIBRARIES", helper)
            .env("DYLD_HUNIN_LAUNCH", service);
        Ok(Self(port))
    }
    pub(in crate::native) fn accept(
        self,
        pid: u32,
        budget: Duration,
        stop: Option<&AtomicBool>,
    ) -> Result<Task> {
        // a cold universal image can spend several seconds in startup. keep a
        // ceiling for commands that run without loading the launch library.
        let budget = budget.min(Duration::from_secs(5));
        let stop = stop.map_or(std::ptr::null(), |flag| std::ptr::from_ref(flag).cast());
        let mut task = Task {
            port: 0,
            base: 0,
            uuid: [0; 16],
        };
        // safety: each output is uniquely borrowed and the stop flag, if supplied,
        // lives for the entire call. the observer retains no pointers.
        let kr = unsafe {
            hunin_accept(
                self.0,
                pid as i32,
                budget.as_nanos().div_ceil(1_000_000) as u32,
                stop,
                cancelled,
                &mut task.base,
                task.uuid.as_mut_ptr(),
                &mut task.port,
            )
        };
        if kr != 0 || task.port == 0 || task.base == 0 {
            return Err(Error::new(
                ErrorKind::CollectorFailure,
                format!("Mach launch handshake unavailable ({kr}), application was started once"),
            ));
        }
        Ok(task)
    }
}
impl Drop for Launch {
    fn drop(&mut self) {
        unsafe {
            mach_port_mod_refs(mach_task_self(), self.0, MACH_PORT_RIGHT_RECEIVE, -1);
        }
    }
}
impl Drop for Task {
    fn drop(&mut self) {
        if self.port != 0 {
            unsafe {
                mach_port_deallocate(mach_task_self(), self.port);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn publish_once_and_reject_changed_helper() {
        let area = tempfile::tempdir().unwrap();
        let path = cached(area.path()).unwrap();
        let ino = fs::metadata(&path).unwrap().ino();
        assert_eq!(
            fs::metadata(cached(area.path()).unwrap()).unwrap().ino(),
            ino
        );
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"wrong").unwrap();
        assert!(cached(area.path()).is_err());
    }

    #[test]
    #[ignore = "build with HUNIN_MACOS_SIGN_IDENTITY=- for ad hoc release verification"]
    fn published_helper_retains_hardened_signature() {
        let area = tempfile::tempdir().unwrap();
        let helper = cached(area.path()).unwrap();
        let signature = Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict", "--verbose=4"])
            .arg(&helper)
            .output()
            .unwrap();
        assert!(signature.status.success(), "{signature:?}");
        let details = Command::new("/usr/bin/codesign")
            .args(["--display", "--verbose=4"])
            .arg(&helper)
            .output()
            .unwrap();
        let description = String::from_utf8_lossy(&details.stderr);
        assert!(
            description
                .lines()
                .any(|line| line.starts_with("CodeDirectory ") && line.contains("runtime")),
            "{description}"
        );
    }

    #[test]
    fn stop_interrupts_startup_when_the_child_never_announces_itself() {
        let mut command = Command::new("/bin/sleep");
        let launch = Launch::prepare(&mut command).unwrap();
        command
            .env_remove("DYLD_INSERT_LIBRARIES")
            .env_remove("DYLD_HUNIN_LAUNCH");
        let mut child = command.arg("10").spawn().unwrap();
        let stop = AtomicBool::new(false);
        let start = std::time::Instant::now();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                stop.store(true, Ordering::Release);
            });
            launch.accept(child.id(), Duration::from_secs(5), Some(&stop))
        });
        let elapsed = start.elapsed();
        let _ = child.kill();
        child.wait().unwrap();
        assert!(result.is_err());
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    }

    #[test]
    fn handshake_binds_the_launched_process() {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "no-such-test"])
            .stdout(std::process::Stdio::null());
        let launch = Launch::prepare(&mut command).unwrap();
        let mut child = command.spawn().unwrap();
        let task = launch.accept(child.id(), Duration::from_secs(5), None);
        assert!(child.wait().unwrap().success());
        assert_ne!(task.unwrap().uuid, [0; 16]);
    }
}
