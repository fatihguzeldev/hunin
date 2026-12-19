use crate::os;
#[cfg(windows)]
use crate::os::WindowsJob;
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

/// keeps ownership of an unmodified command even when observation fails or the
/// process exits before its identity can be read. the callback never owns reaping.
pub struct LaunchedProcess {
    child: Child,
    #[cfg(unix)]
    scope: OwnedScope,
    exited: Option<ExitStatus>,
    #[cfg(windows)]
    job: Option<WindowsJob>,
}
impl LaunchedProcess {
    /// preserve caller-selected stdio. for a windows job, arm before primary
    /// thread resume. on unix arm as soon as spawn returns.
    pub fn spawn<T>(
        command: &mut Command,
        scope: OwnedScope,
        arm: impl FnOnce(u32) -> T,
    ) -> Result<(Self, T)> {
        Self::spawn_controlled(command, scope, arm, || true)
    }

    pub(crate) fn spawn_controlled<T>(
        command: &mut Command,
        scope: OwnedScope,
        arm: impl FnOnce(u32) -> T,
        release: impl Fn() -> bool,
    ) -> Result<(Self, T)> {
        if scope == OwnedScope::ProcessGroup {
            os::prepare_group(command);
        }
        if !release() {
            return Err(Error::invalid("launch cancelled before spawn"));
        }
        let child = command.spawn()?;
        let pid = child.id();
        let launched = Self {
            child,
            #[cfg(unix)]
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
                if !os::leader_exited(&self.child)? {
                    return Ok(None);
                }
                os::stop_group(&self.child)?;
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
            os::wait_child(&self.child, timeout.saturating_sub(start.elapsed()))?;
            #[cfg(unix)]
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(windows)]
    fn terminate(&mut self) -> Result<()> {
        if let Some(job) = &self.job {
            job.terminate()
        } else {
            Ok(self.child.kill()?)
        }
    }

    pub fn cancel(&mut self, graceful: Duration, forced: Duration) -> Result<ExitStatus> {
        if let Some(status) = self.exited {
            return Ok(status);
        }

        #[cfg(unix)]
        os::signal(
            &self.child,
            self.scope == OwnedScope::ProcessGroup,
            libc::SIGTERM,
        )?;
        #[cfg(windows)]
        self.terminate()?;
        match self.wait(graceful) {
            Ok(status) => Ok(status),
            Err(error) if error.kind == ErrorKind::Timeout => {
                #[cfg(unix)]
                os::signal(
                    &self.child,
                    self.scope == OwnedScope::ProcessGroup,
                    libc::SIGKILL,
                )?;
                #[cfg(windows)]
                self.terminate()?;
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
                let _ = os::signal(&self.child, true, libc::SIGKILL);
            }
            let _ = self.child.kill();
            let _ = self.wait(Duration::from_secs(2));
        }
    }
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
                os::stop_group(&self.launched.child).map_err(std::io::Error::other)?;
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

/// capability plans permit only explicitly supplied environment variables.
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
        // node needs the windows system directory for crypto initialization.
        // ask the os directly so a caller's environment cannot redirect it.
        #[cfg(windows)]
        command.env("SystemRoot", os::system_root()?);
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
