use super::{executable, parse_time_samples};
use crate::native::{Language, Profile};
use crate::process::control::{OwnedProcess, OwnedScope};
use crate::process::{ProcessInstance, inspect_process};
use crate::{
    process::{Error, ErrorKind, Result},
    tools,
};
use std::{
    ffi::CString,
    fs::OpenOptions,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    process::Stdio,
    time::Instant,
};
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
unsafe extern "C" {
    fn notify_register_file_descriptor(
        name: *const libc::c_char,
        fd: *mut i32,
        flags: i32,
        token: *mut i32,
    ) -> u32;
    fn notify_cancel(token: i32) -> u32;
}
struct Notification {
    fd: OwnedFd,
    token: i32,
}
impl Notification {
    fn register(name: &str) -> Result<Self> {
        let name = CString::new(name).map_err(|_| Error::invalid("invalid notification name"))?;
        let mut fd = -1;
        let mut token = -1;
        let status =
            unsafe { notify_register_file_descriptor(name.as_ptr(), &mut fd, 0, &mut token) };
        if status != 0 || fd < 0 {
            return Err(Error::new(
                ErrorKind::CollectorFailure,
                format!("notify registration failed:{status}"),
            ));
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        unsafe {
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }
        Ok(Self { fd, token })
    }
    fn observed(&self) -> Result<bool> {
        let mut fd = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let n = unsafe { libc::poll(&mut fd, 1, 0) };
        if n < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if n == 0 {
            return Ok(false);
        }
        if fd.revents & libc::POLLIN == 0 {
            return Err(Error::new(
                ErrorKind::CollectorFailure,
                "xctrace notify descriptor closed",
            ));
        }
        let mut token = [0u8; 4];
        if unsafe { libc::read(fd.fd, token.as_mut_ptr().cast(), 4) } != 4 {
            return Err(Error::new(
                ErrorKind::CollectorFailure,
                "short readiness notification",
            ));
        }
        Ok(true)
    }
}
impl Drop for Notification {
    fn drop(&mut self) {
        unsafe {
            notify_cancel(self.token);
        }
    }
}
pub struct XctraceRecording {
    child: OwnedProcess,
    pub path: PathBuf,
    pub version: String,
    temporary: PathBuf,
    clock: String,
}
impl XctraceRecording {
    pub fn start(
        target: &ProcessInstance,
        temporary: &Path,
        ready_timeout: Duration,
    ) -> Result<Self> {
        if !target.same_instance(&inspect_process(target.pid)?) {
            return Err(Error::new(
                ErrorKind::InstanceChanged,
                "xctrace target changed",
            ));
        }
        let (executable, version) = executable(temporary)?;
        let id =
            hunin_core::project::Project::new_id().map_err(|e| Error::invalid(e.to_string()))?;
        let notify_name = format!("org.hunin.xctrace.{id}");
        let notification = Notification::register(&notify_name)?;
        let path = temporary.join(format!("native-{id}.trace"));
        let log = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(temporary.join(format!("native-{id}.log")))?;
        let mut command = Command::new(executable);
        command
            .args(["record", "--template", "Time Profiler", "--attach"])
            .arg(target.pid.to_string())
            .arg("--output")
            .arg(&path)
            .args([
                "--notify-tracing-started",
                &notify_name,
                "--time-limit",
                "60s",
                "--no-prompt",
            ])
            .env("TMPDIR", temporary)
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log));
        let mut child = OwnedProcess::spawn(&mut command, OwnedScope::ProcessGroup)?;
        let start = Instant::now();
        loop {
            if notification.observed()? {
                break;
            }
            if let Some(status) = child.poll()? {
                return Err(Error::new(
                    ErrorKind::CollectorFailure,
                    format!("xctrace exited before recording-ready:{status}"),
                ));
            }
            if start.elapsed() >= ready_timeout {
                return Err(Error::new(
                    ErrorKind::Timeout,
                    "xctrace recording-ready notification timed out",
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if !target.same_instance(&inspect_process(target.pid)?) {
            return Err(Error::new(
                ErrorKind::InstanceChanged,
                "xctrace target changed while arming",
            ));
        }
        Ok(Self {
            child,
            path,
            version,
            temporary: temporary.into(),
            clock: format!("macos.xctrace.relative-ns:{id}"),
        })
    }
    pub fn stop(mut self, language: Language) -> Result<Profile> {
        let pid = self.child.instance().pid;
        if unsafe { libc::kill(pid as i32, libc::SIGINT) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if !self.child.wait(Duration::from_secs(5))?.success() {
            return Err(Error::new(
                ErrorKind::CollectorFailure,
                "xctrace recording finalization failed",
            ));
        }
        let (executable, _) = executable(&self.temporary)?;
        let export = tools::require_success(tools::run(
            Command::new(&executable)
                .args(["export", "--input"])
                .arg(&self.path)
                .args([
                    "--xpath",
                    "/trace-toc/run[@number=\"1\"]/data/table[@schema=\"time-sample\"]",
                ]),
            &self.temporary,
            Duration::from_secs(30),
            64 * 1024 * 1024,
        )?)?;
        let mut profile = parse_time_samples(&export.stdout, language, &self.clock)?;
        profile.metadata["xctrace_version"] = self.version.into();
        Ok(profile)
    }
}
