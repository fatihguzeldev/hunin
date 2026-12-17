use crate::process::{
    Error, ErrorKind, ProcessInstance, ResourceSnapshot, Result, inspect_process, read_resources,
};
use std::{
    io::Write,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

pub struct BorrowedProcess {
    instance: ProcessInstance,
    closed: bool,
}
impl BorrowedProcess {
    pub fn attach(expected: ProcessInstance) -> Result<Self> {
        let instance = inspect_process(expected.pid)?;
        if !expected.same_instance(&instance) {
            return Err(Error::new(
                ErrorKind::InstanceChanged,
                "borrowed target instance changed",
            ));
        }
        Ok(Self {
            instance,
            closed: false,
        })
    }
    pub fn snapshot(&self) -> Result<ResourceSnapshot> {
        if self.closed {
            return Err(Error::invalid("borrowed source is closed"));
        }
        read_resources(&self.instance)
    }
    pub fn stop(&mut self) {
        self.closed = true;
    }
    pub fn instance(&self) -> &ProcessInstance {
        &self.instance
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnedScope {
    Process,
    ProcessGroup,
}

pub struct OwnedProcess {
    launched: LaunchedProcess,
    instance: ProcessInstance,
    gate_released: bool,
}

impl OwnedProcess {
    pub fn spawn(command: &mut Command, scope: OwnedScope) -> Result<Self> {
        command.stdin(Stdio::piped());
        let (launched, ()) = LaunchedProcess::spawn(command, scope, |_| ())?;
        let instance = inspect_process(launched.id())?;
        Ok(Self {
            launched,
            instance,
            gate_released: false,
        })
    }
    pub fn instance(&self) -> &ProcessInstance {
        &self.instance
    }
    pub fn take_stdout(&mut self) -> Option<std::process::ChildStdout> {
        self.launched.child.stdout.take()
    }
    pub fn take_stderr(&mut self) -> Option<std::process::ChildStderr> {
        self.launched.child.stderr.take()
    }
    pub fn release(&mut self, bytes: &[u8]) -> Result<()> {
        if self.gate_released || bytes.is_empty() || bytes.len() > 512 {
            return Err(Error::invalid(
                "one gate release of 1..512 bytes is permitted",
            ));
        }
        self.gate_released = true;
        self.launched
            .child
            .stdin
            .as_mut()
            .ok_or_else(|| Error::invalid("owned target has no input gate"))?
            .write_all(bytes)?;
        self.launched.child.stdin.as_mut().unwrap().flush()?;
        Ok(())
    }
    pub fn poll(&mut self) -> Result<Option<ExitStatus>> {
        self.launched.poll()
    }
    pub fn wait(&mut self, timeout: Duration) -> Result<ExitStatus> {
        self.launched.wait(timeout)
    }
    pub fn cancel(&mut self, graceful: Duration, forced: Duration) -> Result<ExitStatus> {
        self.launched.cancel(graceful, forced)
    }
}

/// Keeps ownership of an unmodified command even when observation fails or the
/// process exits before its identity can be read. The callback never owns reaping.
pub struct LaunchedProcess {
    child: Child,
    #[cfg_attr(windows, allow(dead_code))]
    scope: OwnedScope,
    exited: Option<ExitStatus>,
    #[cfg(windows)]
    job: Option<WindowsJob>,
}
impl LaunchedProcess {
    /// Preserve caller-selected stdio. For a Windows job, arm before primary
    /// thread resume. On Unix arm as soon as spawn returns.
    pub fn spawn<T>(
        command: &mut Command,
        scope: OwnedScope,
        arm: impl FnOnce(u32) -> T,
    ) -> Result<(Self, T)> {
        Self::spawn_controlled(command, scope, arm, || true)
    }

    pub(super) fn spawn_controlled<T>(
        command: &mut Command,
        scope: OwnedScope,
        arm: impl FnOnce(u32) -> T,
        release: impl Fn() -> bool,
    ) -> Result<(Self, T)> {
        #[cfg(unix)]
        if scope == OwnedScope::ProcessGroup {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(windows)]
        if scope == OwnedScope::ProcessGroup {
            use std::os::windows::process::CommandExt;
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_SUSPENDED);
        }
        if !release() {
            return Err(Error::invalid("launch cancelled before spawn"));
        }
        let child = command.spawn()?;
        let pid = child.id();
        let launched = Self {
            child,
            scope,
            exited: None,
            #[cfg(windows)]
            job: None,
        };
        #[cfg(windows)]
        if scope == OwnedScope::ProcessGroup {
            let (job, result) =
                WindowsJob::start(&launched.child, || arm(pid), release).map_err(|e| {
                    Error::new(ErrorKind::CleanupPending, format!("suspended launch: {e}"))
                })?;
            let mut launched = launched;
            launched.job = Some(job);
            return Ok((launched, result));
        }
        Ok((launched, arm(pid)))
    }
    pub fn id(&self) -> u32 {
        self.child.id()
    }
    pub fn poll(&mut self) -> Result<Option<ExitStatus>> {
        if self.exited.is_none() {
            #[cfg(unix)]
            if self.scope == OwnedScope::ProcessGroup {
                let mut information: libc::siginfo_t = unsafe { std::mem::zeroed() };
                if unsafe {
                    libc::waitid(
                        libc::P_PID,
                        self.child.id() as libc::id_t,
                        &mut information,
                        libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                    )
                } != 0
                {
                    return Err(std::io::Error::last_os_error().into());
                }
                if unsafe { information.si_pid() } == 0 {
                    return Ok(None);
                }
                // Keep the unreaped leader's pid reserved until its accepted group has been stopped.
                stop_group(self.child.id())?;
            }
            let status = self.child.try_wait()?;
            #[cfg(windows)]
            if status.is_some()
                && let Some(job) = &self.job
            {
                job.terminate()?;
            }
            self.exited = status;
        }
        Ok(self.exited)
    }
    pub fn wait(&mut self, timeout: Duration) -> Result<ExitStatus> {
        let start = Instant::now();
        loop {
            if let Some(status) = self.poll()? {
                return Ok(status);
            }
            if start.elapsed() >= timeout {
                return Err(Error::new(
                    ErrorKind::Timeout,
                    "owned process wait timed out",
                ));
            }
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                use windows_sys::Win32::{
                    Foundation::{WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
                    System::Threading::{INFINITE, WaitForSingleObject},
                };
                // Keep the wait finite even for durations larger than a DWORD.
                let ms = timeout
                    .saturating_sub(start.elapsed())
                    .as_nanos()
                    .div_ceil(1_000_000)
                    .min(u128::from(INFINITE - 1)) as u32;
                // SAFETY: the child owns this process handle for the whole wait.
                match unsafe { WaitForSingleObject(self.child.as_raw_handle(), ms) } {
                    WAIT_OBJECT_0 | WAIT_TIMEOUT => (),
                    WAIT_FAILED => return Err(std::io::Error::last_os_error().into()),
                    _ => {
                        return Err(Error::new(
                            ErrorKind::CollectorFailure,
                            "unexpected process wait state",
                        ));
                    }
                }
            }
            #[cfg(unix)]
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    pub fn cancel(&mut self, graceful: Duration, forced: Duration) -> Result<ExitStatus> {
        if let Some(status) = self.exited {
            return Ok(status);
        }
        #[cfg(unix)]
        {
            let pid = if self.scope == OwnedScope::ProcessGroup {
                -(self.child.id() as i32)
            } else {
                self.child.id() as i32
            };
            if unsafe { libc::kill(pid, libc::SIGTERM) } != 0
                && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
            {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        #[cfg(windows)]
        {
            if let Some(job) = &self.job {
                job.terminate()?;
            } else {
                self.child.kill()?;
            }
        }
        match self.wait(graceful) {
            Ok(status) => Ok(status),
            Err(error) if error.kind == ErrorKind::Timeout => {
                #[cfg(unix)]
                {
                    let pid = if self.scope == OwnedScope::ProcessGroup {
                        -(self.child.id() as i32)
                    } else {
                        self.child.id() as i32
                    };
                    if unsafe { libc::kill(pid, libc::SIGKILL) } != 0
                        && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
                    {
                        return Err(std::io::Error::last_os_error().into());
                    }
                }
                #[cfg(windows)]
                {
                    if let Some(job) = &self.job {
                        job.terminate()?;
                    } else {
                        self.child.kill()?;
                    }
                }
                self.wait(forced)
            }
            Err(error) => Err(error),
        }
    }
}
impl Drop for LaunchedProcess {
    fn drop(&mut self) {
        if self.exited.is_none() {
            #[cfg(unix)]
            if self.scope == OwnedScope::ProcessGroup {
                unsafe {
                    libc::kill(-(self.child.id() as i32), libc::SIGKILL);
                }
            }
            let _ = self.child.kill();
            let _ = self.wait(Duration::from_secs(2));
        }
    }
}

// std::process::Child does not expose its primary thread on stable Rust.
// Inspect only the suspended child and keep its thread handle through arming.
#[cfg(windows)]
fn suspended_thread(child: &Child) -> Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS},
        System::{Diagnostics::ProcessSnapshotting::*, Threading::*},
    };

    let mut snapshot = std::ptr::null_mut();
    let status =
        unsafe { PssCaptureSnapshot(child.as_raw_handle(), PSS_CAPTURE_THREADS, 0, &mut snapshot) };
    if status != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(status as i32).into());
    }
    let mut marker = std::ptr::null_mut();
    let mut entry = PSS_THREAD_ENTRY::default();
    let mut status = unsafe { PssWalkMarkerCreate(std::ptr::null(), &mut marker) };
    if status == ERROR_SUCCESS {
        let walk = |entry: &mut PSS_THREAD_ENTRY| unsafe {
            PssWalkSnapshot(
                snapshot,
                PSS_WALK_THREADS,
                marker,
                std::ptr::from_mut(entry).cast(),
                std::mem::size_of_val(entry) as u32,
            )
        };
        status = walk(&mut entry);
        if status == ERROR_SUCCESS && walk(&mut PSS_THREAD_ENTRY::default()) != ERROR_NO_MORE_ITEMS
        {
            status = windows_sys::Win32::Foundation::ERROR_INVALID_DATA;
        }
        unsafe {
            PssWalkMarkerFree(marker);
        }
    }
    unsafe {
        PssFreeSnapshot(GetCurrentProcess(), snapshot);
    }
    if status != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(status as i32).into());
    }
    let raw = unsafe {
        OpenThread(
            THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            entry.ThreadId,
        )
    };
    if raw.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: OpenThread returned a new owned handle.
    let thread = unsafe { OwnedHandle::from_raw_handle(raw) };
    if entry.ProcessId != child.id() || unsafe { GetProcessIdOfThread(raw) } != child.id() {
        return Err(Error::new(
            ErrorKind::InstanceChanged,
            "suspended thread owner changed",
        ));
    }
    Ok(thread)
}

#[cfg(windows)]
pub(crate) struct WindowsJob(windows_sys::Win32::Foundation::HANDLE);
#[cfg(windows)]
impl WindowsJob {
    pub(crate) fn assign_and_resume(child: &Child) -> Result<Self> {
        Self::start(child, || (), || true).map(|(job, ())| job)
    }
    fn start<T>(
        child: &Child,
        arm: impl FnOnce() -> T,
        release: impl Fn() -> bool,
    ) -> Result<(Self, T)> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::{JobObjects::*, Threading::ResumeThread};
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let job = Self(raw);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
            || unsafe { AssignProcessToJobObject(raw, child.as_raw_handle()) } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let primary = suspended_thread(child)?;
        let observation = arm();
        if !release() {
            // Keep the primary thread suspended for the owner's cancellation.
            return Ok((job, observation));
        }
        match unsafe { ResumeThread(primary.as_raw_handle()) } {
            1 => (),
            u32::MAX => return Err(std::io::Error::last_os_error().into()),
            _ => {
                return Err(Error::new(
                    ErrorKind::CollectorFailure,
                    "unexpected primary suspend count",
                ));
            }
        }
        Ok((job, observation))
    }
    pub(crate) fn terminate(&self) -> Result<()> {
        if unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
}
#[cfg(windows)]
impl Drop for WindowsJob {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(unix)]
pub(crate) fn stop_group(leader: u32) -> Result<()> {
    if unsafe { libc::kill(-(leader as i32), libc::SIGKILL) } == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        return Ok(());
    }
    // Darwin reports EPERM for a group whose sole remaining member is its unreaped leader.
    if error.raw_os_error() == Some(libc::EPERM) {
        for pid in crate::os::pids()? {
            if pid != leader && unsafe { libc::getpgid(pid as i32) } == leader as i32 {
                return Err(error.into());
            }
        }
        return Ok(());
    }
    Err(error.into())
}

impl hunin_core::execution::ExecutionChild for OwnedProcess {
    fn id(&self) -> u32 {
        self.instance.pid
    }
    fn take_stdin(&mut self) -> Option<std::process::ChildStdin> {
        self.launched.child.stdin.take()
    }
    fn take_stdout(&mut self) -> Option<std::process::ChildStdout> {
        self.launched.child.stdout.take()
    }
    fn take_stderr(&mut self) -> Option<std::process::ChildStderr> {
        self.launched.child.stderr.take()
    }
    fn poll(&mut self) -> std::io::Result<Option<ExitStatus>> {
        OwnedProcess::poll(self).map_err(std::io::Error::other)
    }
    fn terminate(&mut self) -> std::io::Result<()> {
        if self.launched.exited.is_some() {
            return Ok(());
        }
        #[cfg(unix)]
        {
            if self.launched.scope == OwnedScope::ProcessGroup {
                stop_group(self.instance.pid).map_err(std::io::Error::other)?;
            } else {
                self.launched.child.kill()?;
            }
        }
        #[cfg(windows)]
        {
            if let Some(job) = &self.launched.job {
                job.terminate().map_err(std::io::Error::other)?;
            } else {
                self.launched.child.kill()?;
            }
        }
        Ok(())
    }
    fn reap(&mut self) -> std::io::Result<ExitStatus> {
        self.wait(Duration::from_secs(5))
            .map_err(std::io::Error::other)
    }
}

pub fn spawn_prepared(
    spec: &hunin_core::execution::PreparedLaunch,
    scope: OwnedScope,
) -> Result<hunin_core::execution::PreparedProcess> {
    spawn_prepared_with_environment(spec, scope, true)
}

/// Capability plans permit only explicitly supplied environment variables.
pub fn spawn_prepared_with_environment(
    spec: &hunin_core::execution::PreparedLaunch,
    scope: OwnedScope,
    inherit: bool,
) -> Result<hunin_core::execution::PreparedProcess> {
    if !spec.program.is_absolute()
        || !spec.directory.is_absolute()
        || spec.stdout_limit > 16 * 1024 * 1024
    {
        return Err(Error::invalid(
            "prepared launch requires absolute paths and output bound at most 16 mib",
        ));
    }
    let mut environment = spec.environment.clone();
    let protocol = hunin_core::execution::ControlProtocol::prepare(&mut environment)
        .map_err(|error| Error::new(ErrorKind::InvalidInput, error.to_string()))?;
    let mut command = Command::new(&spec.program);
    if !inherit {
        command.env_clear();
    }
    command
        .args(&spec.args)
        .current_dir(&spec.directory)
        .env_remove("HUNIN_CONTROL_PROTOCOL")
        .env_remove("HUNIN_CONTROL_TOKEN")
        .envs(&environment)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = OwnedProcess::spawn(&mut command, scope)?;
    hunin_core::execution::PreparedProcess::from_child_with_protocol(
        Box::new(child),
        spec.stdout_limit,
        protocol,
    )
    .map_err(|e| Error::new(ErrorKind::CollectorFailure, e.to_string()))
}

#[cfg(windows)]
unsafe impl Send for WindowsJob {}
