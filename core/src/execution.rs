use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

mod protocol;
pub use protocol::ControlProtocol;

#[derive(Clone, Debug)]
pub struct PreparedLaunch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub directory: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub stdout_limit: usize,
}

fn retain_output(bytes: &mut Vec<u8>, truncated: &mut bool, input: &[u8], limit: usize) {
    let remaining = limit.saturating_sub(bytes.len());
    bytes.extend_from_slice(&input[..input.len().min(remaining)]);
    *truncated |= input.len() > remaining;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionPhase {
    AwaitingReadiness,
    Ready,
    Running,
    Exited,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionBoundary {
    CompletionAcknowledgment,
    ProcessExit,
}

#[derive(Clone, Debug)]
pub struct ExecutionOutcome {
    pub exit_code: Option<i32>,
    pub success: bool,
    pub cancelled: bool,
    pub elapsed: Duration,
    pub measured_elapsed: Option<Duration>,
    pub measurement_end: Option<ExecutionBoundary>,
    pub stdout: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr: Vec<u8>,
    pub stderr_truncated: bool,
    pub cleanup_pending: bool,
}

#[derive(Debug)]
pub enum ExecutionError {
    Invalid(&'static str),
    Io(io::Error),
    Readiness(String),
    Deadline(&'static str),
}

impl std::fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(s) | Self::Deadline(s) => f.write_str(s),
            Self::Io(e) => e.fmt(f),
            Self::Readiness(e) => write!(f, "source readiness failed: {e}"),
        }
    }
}

impl std::error::Error for ExecutionError {}
impl From<io::Error> for ExecutionError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

pub trait ExecutionChild: Send {
    fn id(&self) -> u32;
    fn take_stdin(&mut self) -> Option<ChildStdin>;
    fn take_stdout(&mut self) -> Option<ChildStdout>;
    fn take_stderr(&mut self) -> Option<ChildStderr>;
    fn poll(&mut self) -> io::Result<Option<ExitStatus>>;
    fn terminate(&mut self) -> io::Result<()>;
    fn reap(&mut self) -> io::Result<ExitStatus>;
}

struct DirectChild(Child);

impl ExecutionChild for DirectChild {
    fn id(&self) -> u32 {
        self.0.id()
    }
    fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.0.stdin.take()
    }
    fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.0.stdout.take()
    }
    fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.0.stderr.take()
    }
    fn poll(&mut self) -> io::Result<Option<ExitStatus>> {
        self.0.try_wait()
    }
    fn terminate(&mut self) -> io::Result<()> {
        self.0.kill()
    }
    fn reap(&mut self) -> io::Result<ExitStatus> {
        self.0.wait()
    }
}

pub struct PreparedProcess {
    child: Option<Box<dyn ExecutionChild>>,
    input: Option<ChildStdin>,
    ready: Receiver<Result<(), String>>,
    output: Receiver<(Vec<u8>, bool)>,
    errors: Receiver<(Vec<u8>, bool)>,
    captured_errors: Option<(Vec<u8>, bool)>,
    terminal_outcome: Option<ExecutionOutcome>,
    output_done: bool,
    errors_done: bool,
    completion: Receiver<Result<Instant, String>>,
    completed_at: Option<Instant>,
    phase: ExecutionPhase,
    started: Instant,
    released: Option<Instant>,
}

impl PreparedProcess {
    // Ownership is this direct child only; descendants are never selected by pid matching.
    pub fn spawn(spec: &PreparedLaunch) -> Result<Self, ExecutionError> {
        if !spec.program.is_absolute()
            || !spec.directory.is_absolute()
            || spec.stdout_limit > 16 * 1024 * 1024
        {
            return Err(ExecutionError::Invalid(
                "launch requires absolute paths and a stdout bound at most 16 mib",
            ));
        }
        let started = Instant::now();
        let mut environment = spec.environment.clone();
        let protocol = ControlProtocol::prepare(&mut environment)?;
        let child = Command::new(&spec.program)
            .args(&spec.args)
            .current_dir(&spec.directory)
            .env_remove("HUNIN_CONTROL_PROTOCOL")
            .env_remove("HUNIN_CONTROL_TOKEN")
            .envs(&environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut process = Self::from_child_with_protocol(
            Box::new(DirectChild(child)),
            spec.stdout_limit,
            protocol,
        )?;
        process.started = started;
        Ok(process)
    }

    /// Adopts a child using the legacy first-line readiness and plain completion protocol.
    pub fn from_child(
        child: Box<dyn ExecutionChild>,
        limit: usize,
    ) -> Result<Self, ExecutionError> {
        Self::from_child_with_protocol(child, limit, ControlProtocol::legacy())
    }

    /// The protocol must be prepared before starting the child with its resulting environment.
    pub fn from_child_with_protocol(
        mut child: Box<dyn ExecutionChild>,
        limit: usize,
        protocol: ControlProtocol,
    ) -> Result<Self, ExecutionError> {
        let input = child.take_stdin();
        let stdout = child.take_stdout();
        if limit > 16 * 1024 * 1024 || input.is_none() || stdout.is_none() {
            let _ = child.terminate();
            std::thread::spawn(move || {
                let _ = child.reap();
            });
            return Err(ExecutionError::Invalid(
                "prepared child needs bounded stdin/stdout pipes",
            ));
        }
        let stdout = stdout.expect("checked stdout");
        let (errors_tx, errors) = mpsc::sync_channel(1);
        if let Some(mut stderr) = child.take_stderr() {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let mut buffer = [0; 8192];
                let mut truncated = false;
                loop {
                    match stderr.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => {
                            retain_output(&mut bytes, &mut truncated, &buffer[..n], limit);
                        }
                        Err(_) => {
                            truncated = true;
                            break;
                        }
                    }
                }
                let _ = errors_tx.send((bytes, truncated));
            });
        } else {
            let _ = errors_tx.send((Vec::new(), false));
        }
        let (ready_tx, ready) = mpsc::sync_channel(1);
        let (output_tx, output) = mpsc::sync_channel(1);
        let (completion_tx, completion) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            protocol::read_stdout(stdout, limit, protocol, ready_tx, completion_tx, output_tx);
        });
        Ok(Self {
            child: Some(child),
            input,
            ready,
            output,
            errors,
            captured_errors: None,
            terminal_outcome: None,
            output_done: false,
            errors_done: false,
            completion,
            completed_at: None,
            phase: ExecutionPhase::AwaitingReadiness,
            started: Instant::now(),
            released: None,
        })
    }

    pub fn id(&self) -> u32 {
        self.child.as_ref().expect("owned child").id()
    }
    pub fn phase(&self) -> ExecutionPhase {
        self.phase
    }

    pub fn await_ready(&mut self, deadline: Duration) -> Result<(), ExecutionError> {
        if self.phase != ExecutionPhase::AwaitingReadiness {
            return Err(ExecutionError::Invalid(
                "readiness is only accepted before execution",
            ));
        }
        match self.ready.recv_timeout(deadline) {
            Ok(Ok(())) => {
                self.phase = ExecutionPhase::Ready;
                Ok(())
            }
            Ok(Err(e)) => {
                self.captured_errors = self.errors.recv_timeout(Duration::from_millis(100)).ok();
                let diagnostic = self
                    .captured_errors
                    .as_ref()
                    .map(|(bytes, _)| String::from_utf8_lossy(bytes).into_owned())
                    .unwrap_or_default();
                Err(ExecutionError::Readiness(format!("{e}; {diagnostic}")))
            }
            Err(_) => Err(ExecutionError::Deadline(
                "source readiness deadline exceeded",
            )),
        }
    }

    pub fn release(&mut self) -> Result<(), ExecutionError> {
        if self.phase != ExecutionPhase::Ready {
            return Err(ExecutionError::Invalid(
                "work requires acknowledged source readiness",
            ));
        }
        let released = Instant::now();
        self.input
            .as_mut()
            .ok_or(ExecutionError::Invalid("closed input"))?
            .write_all(b"HUNIN_GO\n")?;
        self.released = Some(released);
        self.phase = ExecutionPhase::Running;
        Ok(())
    }

    pub fn work_complete(&mut self) -> Result<bool, ExecutionError> {
        self.wait_for_work(Duration::ZERO)
    }

    /// Wait for the held target's acknowledgment, or return false at the next sampling deadline.
    pub fn wait_for_work(&mut self, timeout: Duration) -> Result<bool, ExecutionError> {
        if self.completed_at.is_some() {
            return Ok(true);
        }
        match self.completion.recv_timeout(timeout) {
            Ok(Ok(completed_at)) => {
                if self.released.is_none_or(|released| completed_at < released) {
                    return Err(ExecutionError::Readiness(
                        "work completion preceded work release".into(),
                    ));
                }
                self.completed_at = Some(completed_at);
                Ok(true)
            }
            Ok(Err(error)) => Err(ExecutionError::Readiness(error)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(false),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(ExecutionError::Readiness(
                "work completion channel closed".into(),
            )),
        }
    }

    pub fn acknowledged_elapsed(&self) -> Option<Duration> {
        self.completed_at
            .zip(self.released)
            .map(|(end, start)| end.saturating_duration_since(start))
    }

    pub fn finish(&mut self) -> Result<(), ExecutionError> {
        if self.phase != ExecutionPhase::Running || self.completed_at.is_none() {
            return Err(ExecutionError::Invalid(
                "final exit requires work completion acknowledgment",
            ));
        }
        self.input
            .take()
            .ok_or(ExecutionError::Invalid("closed input"))?
            .write_all(b"HUNIN_EXIT\n")?;
        Ok(())
    }

    fn poll_exit(&mut self, deadline: Duration) -> Result<Option<ExitStatus>, ExecutionError> {
        let until = Instant::now()
            .checked_add(deadline)
            .ok_or(ExecutionError::Invalid("invalid deadline"))?;
        loop {
            if let Some(status) = self.child.as_mut().expect("owned child").poll()? {
                return Ok(Some(status));
            }
            if Instant::now() >= until {
                return Ok(None);
            }
            std::thread::sleep(
                Duration::from_millis(2).min(until.saturating_duration_since(Instant::now())),
            );
        }
    }

    fn outcome(&mut self, status: Option<ExitStatus>, cancelled: bool) -> ExecutionOutcome {
        let elapsed = self.started.elapsed();
        let _ = self.work_complete();
        let measured_elapsed = self.released.map(|released| {
            self.completed_at
                .unwrap_or_else(Instant::now)
                .saturating_duration_since(released)
        });
        let measurement_end = self.released.map(|_| {
            if self.completed_at.is_some() {
                ExecutionBoundary::CompletionAcknowledgment
            } else {
                ExecutionBoundary::ProcessExit
            }
        });
        // A descendant may retain stdout; never wait indefinitely for that borrowed descriptor.
        let output = self.output.recv_timeout(Duration::from_millis(100));
        let output_pending = matches!(output, Err(mpsc::RecvTimeoutError::Timeout));
        self.output_done = !output_pending;
        let (stdout, stdout_truncated) = output.unwrap_or((Vec::new(), true));
        let errors = self
            .captured_errors
            .take()
            .map(Ok)
            .unwrap_or_else(|| self.errors.recv_timeout(Duration::from_millis(100)));
        let errors_pending = matches!(errors, Err(mpsc::RecvTimeoutError::Timeout));
        self.errors_done = !errors_pending;
        let (stderr, stderr_truncated) = errors.unwrap_or((Vec::new(), true));
        self.phase = if cancelled {
            ExecutionPhase::Cancelled
        } else {
            ExecutionPhase::Exited
        };
        let outcome = ExecutionOutcome {
            exit_code: status.and_then(|s| s.code()),
            success: status.is_some_and(|s| s.success()),
            cancelled,
            elapsed,
            measured_elapsed,
            measurement_end,
            stdout,
            stdout_truncated,
            stderr,
            stderr_truncated,
            cleanup_pending: status.is_none() || output_pending || errors_pending,
        };
        self.terminal_outcome = Some(outcome.clone());
        outcome
    }

    pub fn wait(&mut self, deadline: Duration) -> Result<ExecutionOutcome, ExecutionError> {
        if !matches!(self.phase, ExecutionPhase::Running | ExecutionPhase::Ready) {
            return Err(ExecutionError::Invalid("execution is not active"));
        }
        let status = self.poll_exit(deadline)?.ok_or(ExecutionError::Deadline(
            "application deadline exceeded; owned child remains active",
        ))?;
        Ok(self.outcome(Some(status), false))
    }

    pub fn cancel(
        &mut self,
        grace: Duration,
        forced: Duration,
    ) -> Result<ExecutionOutcome, ExecutionError> {
        if let Some(outcome) = &self.terminal_outcome {
            return Ok(outcome.clone());
        }
        if matches!(
            self.phase,
            ExecutionPhase::Cancelled | ExecutionPhase::Exited
        ) {
            return Err(ExecutionError::Invalid("execution is already terminal"));
        }
        if let Some(mut input) = self.input.take() {
            let _ = input.write_all(b"HUNIN_STOP\n");
        }
        let mut status = self.poll_exit(grace)?;
        if status.is_none() {
            if let Err(error) = self.child.as_mut().expect("owned child").terminate()
                && self.child.as_mut().expect("owned child").poll()?.is_none()
            {
                return Err(error.into());
            }
            status = self.poll_exit(forced)?;
        }
        Ok(self.outcome(status, true))
    }

    pub fn confirm_cleanup(&mut self, deadline: Duration) -> Result<bool, ExecutionError> {
        let Some(outcome) = self.terminal_outcome.as_mut() else {
            return Err(ExecutionError::Invalid(
                "cleanup confirmation requires a terminal control outcome",
            ));
        };
        if !outcome.cleanup_pending {
            return Ok(true);
        }
        let until = Instant::now()
            .checked_add(deadline)
            .ok_or(ExecutionError::Invalid("invalid cleanup deadline"))?;
        let mut terminated = false;
        loop {
            let status = self.child.as_mut().expect("owned child").poll()?;
            if status.is_none() && !terminated {
                self.child.as_mut().expect("owned child").terminate()?;
                terminated = true;
            }
            if !self.output_done {
                match self.output.try_recv() {
                    Ok((bytes, truncated)) => {
                        outcome.stdout = bytes;
                        outcome.stdout_truncated = truncated;
                        self.output_done = true;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => self.output_done = true,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            if !self.errors_done {
                match self.errors.try_recv() {
                    Ok((bytes, truncated)) => {
                        outcome.stderr = bytes;
                        outcome.stderr_truncated = truncated;
                        self.errors_done = true;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => self.errors_done = true,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            if let Some(status) = status {
                outcome.exit_code = status.code();
                outcome.success = status.success();
            }
            outcome.cleanup_pending = status.is_none() || !self.output_done || !self.errors_done;
            if !outcome.cleanup_pending {
                return Ok(true);
            }
            if Instant::now() >= until {
                return Ok(false);
            }
            std::thread::sleep(
                Duration::from_millis(2).min(until.saturating_duration_since(Instant::now())),
            );
        }
    }
}

impl Drop for PreparedProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take()
            && child.poll().ok().flatten().is_none()
        {
            let _ = child.terminate();
            std::thread::spawn(move || {
                let _ = child.reap();
            });
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
