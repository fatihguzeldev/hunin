use std::io::{self, Write};
use std::process::{ChildStdin, ExitStatus};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

mod child;
mod output;
mod protocol;

pub use child::{ExecutionChild, PreparedLaunch};
use output::Pipe;
pub use protocol::ControlProtocol;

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

pub struct PreparedProcess {
    child: Option<Box<dyn ExecutionChild>>,
    input: Option<ChildStdin>,
    awaiting_start: bool,
    ready: Receiver<Result<Instant, String>>,
    startup_at: Option<Instant>,
    ready_at: Option<Instant>,
    output: Pipe,
    errors: Pipe,
    terminal_outcome: Option<ExecutionOutcome>,
    completion: Receiver<Result<Instant, String>>,
    completed_at: Option<Instant>,
    phase: ExecutionPhase,
    started: Instant,
    released: Option<Instant>,
}

impl PreparedProcess {
    pub fn id(&self) -> u32 {
        self.child.as_ref().expect("owned child").id()
    }
    pub fn phase(&self) -> ExecutionPhase {
        self.phase
    }

    /// only helpers with an explicit startup marker have a separate launch gate.
    /// crossing it never authorizes workload release.
    pub fn await_start(&mut self, timeout: Duration) -> Result<(), ExecutionError> {
        if self.awaiting_start {
            self.startup_at =
                Some(self.wait_for_marker(timeout, "runtime startup deadline exceeded")?);
            self.awaiting_start = false;
        }
        Ok(())
    }

    pub fn await_ready(&mut self, timeout: Duration) -> Result<(), ExecutionError> {
        if self.phase != ExecutionPhase::AwaitingReadiness {
            return Err(ExecutionError::Invalid(
                "readiness is only accepted before execution",
            ));
        }
        // direct callers still get one total deadline even with a two-stage helper.
        let start = Instant::now();
        self.await_start(timeout)?;
        self.ready_at = Some(self.wait_for_marker(
            timeout.saturating_sub(start.elapsed()),
            "source readiness deadline exceeded",
        )?);
        self.phase = ExecutionPhase::Ready;
        Ok(())
    }

    fn wait_for_marker(
        &mut self,
        timeout: Duration,
        expired: &'static str,
    ) -> Result<Instant, ExecutionError> {
        match self.ready.recv_timeout(timeout) {
            Ok(Ok(at)) => Ok(at),
            Ok(Err(e)) => {
                let diagnostic = self.errors.diagnostic();
                Err(ExecutionError::Readiness(format!("{e}; {diagnostic}")))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err(ExecutionError::Deadline(expired)),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(ExecutionError::Readiness("control channel closed".into()))
            }
        }
    }

    /// instants observed by the control reader, independent of polling latency.
    /// a single-gate helper has no separately observed runtime start.
    pub fn startup_at(&self) -> Option<Instant> {
        self.startup_at
    }
    pub fn ready_at(&self) -> Option<Instant> {
        self.ready_at
    }
    pub fn completed_at(&self) -> Option<Instant> {
        self.completed_at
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

    /// wait for the held target's acknowledgment, or return false at the next sampling deadline.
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
        // a descendant may retain stdout; never wait indefinitely for that borrowed descriptor.
        let timeout = Duration::from_millis(100);
        let (stdout, stdout_truncated) = self.output.take(timeout).unwrap_or((Vec::new(), true));
        let (stderr, stderr_truncated) = self.errors.take(timeout).unwrap_or((Vec::new(), true));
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
            cleanup_pending: status.is_none() || self.output.pending() || self.errors.pending(),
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
            if let Some(capture) = self.output.take(Duration::ZERO) {
                (outcome.stdout, outcome.stdout_truncated) = capture;
            }
            if let Some(capture) = self.errors.take(Duration::ZERO) {
                (outcome.stderr, outcome.stderr_truncated) = capture;
            }
            if let Some(status) = status {
                outcome.exit_code = status.code();
                outcome.success = status.success();
            }
            outcome.cleanup_pending =
                status.is_none() || self.output.pending() || self.errors.pending();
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

#[cfg(all(test, unix))]
mod tests;
