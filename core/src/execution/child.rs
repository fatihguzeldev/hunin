use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::Instant;

use super::{
    ControlProtocol, ExecutionError, ExecutionPhase, PreparedProcess, output::Pipe, protocol,
};

const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct PreparedLaunch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub directory: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub stdout_limit: usize,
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

impl PreparedProcess {
    // ownership is this direct child only; descendants are never selected by pid matching.
    pub fn spawn(spec: &PreparedLaunch) -> Result<Self, ExecutionError> {
        if !spec.program.is_absolute()
            || !spec.directory.is_absolute()
            || spec.stdout_limit > MAX_OUTPUT_BYTES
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

    /// adopts a child using the legacy first-line readiness and plain completion protocol.
    pub fn from_child(
        child: Box<dyn ExecutionChild>,
        limit: usize,
    ) -> Result<Self, ExecutionError> {
        Self::from_child_with_protocol(child, limit, ControlProtocol::legacy())
    }

    /// the protocol must be prepared before starting the child with its resulting environment.
    pub fn from_child_with_protocol(
        mut child: Box<dyn ExecutionChild>,
        limit: usize,
        protocol: ControlProtocol,
    ) -> Result<Self, ExecutionError> {
        let input = child.take_stdin();
        let stdout = child.take_stdout();
        if limit > MAX_OUTPUT_BYTES || input.is_none() || stdout.is_none() {
            terminate_and_reap(child);
            return Err(ExecutionError::Invalid(
                "prepared child needs bounded stdin/stdout pipes",
            ));
        }
        let stdout = stdout.expect("checked stdout");
        let errors = Pipe::stderr(child.take_stderr(), limit);
        let awaiting_start = protocol.reports_start;
        let (ready_tx, ready) = mpsc::sync_channel(if awaiting_start { 2 } else { 1 });
        let (output_tx, output) = mpsc::sync_channel(1);
        let (completion_tx, completion) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            protocol::read_stdout(stdout, limit, protocol, ready_tx, completion_tx, output_tx);
        });
        Ok(Self {
            child: Some(child),
            input,
            awaiting_start,
            ready,
            startup_at: None,
            ready_at: None,
            output: Pipe::Pending(output),
            errors,
            terminal_outcome: None,
            completion,
            completed_at: None,
            phase: ExecutionPhase::AwaitingReadiness,
            started: Instant::now(),
            released: None,
        })
    }
}

fn terminate_and_reap(mut child: Box<dyn ExecutionChild>) {
    let _ = child.terminate();
    std::thread::spawn(move || {
        let _ = child.reap();
    });
}

impl Drop for PreparedProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take()
            && child.poll().ok().flatten().is_none()
        {
            terminate_and_reap(child);
        }
    }
}
