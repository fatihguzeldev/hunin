use crate::os;
use crate::process::{Error, ErrorKind, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

static NEXT_OUTPUT: AtomicU64 = AtomicU64::new(0);

struct ChildGuard {
    child: std::process::Child,
    exited: bool,
    #[cfg(windows)]
    job: os::WindowsJob,
}
impl ChildGuard {
    fn poll(&mut self) -> std::io::Result<Option<ExitStatus>> {
        #[cfg(unix)]
        {
            if !os::leader_exited(&self.child)? {
                return Ok(None);
            }
            os::stop_group(&self.child).map_err(std::io::Error::other)?;
        }
        let status = self.child.try_wait()?;
        #[cfg(windows)]
        if status.is_some() {
            self.job.terminate().map_err(std::io::Error::other)?;
        }
        self.exited |= status.is_some();
        Ok(status)
    }
}
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !self.exited {
            #[cfg(windows)]
            let _ = self.job.terminate();
            #[cfg(unix)]
            let _ = os::signal(&self.child, true, libc::SIGKILL);
            let _ = self.child.kill();
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(2) {
                if self.poll().ok().flatten().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn capture_file(directory: &Path, suffix: &str) -> Result<(PathBuf, File)> {
    fs::create_dir_all(directory)?;
    let sequence = NEXT_OUTPUT.fetch_add(1, Ordering::Relaxed);
    let path = directory.join(format!("tool-{}-{sequence}.{suffix}", std::process::id()));
    let mut options = OpenOptions::new();
    options.create_new(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path)?;
    Ok((path, file))
}

pub fn run(
    command: &mut Command,
    directory: &Path,
    timeout: Duration,
    output_limit: u64,
) -> Result<Output> {
    run_cancellable(command, directory, timeout, output_limit, None)
}

pub fn run_cancellable(
    command: &mut Command,
    directory: &Path,
    timeout: Duration,
    output_limit: u64,
    stop: Option<&AtomicBool>,
) -> Result<Output> {
    let check = |_| {
        if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(Error::new(
                ErrorKind::CollectorFailure,
                "owner cancelled preparation",
            ));
        }
        Ok(())
    };
    check(0)?;
    run_file(
        command,
        directory,
        timeout,
        output_limit,
        check,
        |status, out, err| {
            let mut stdout = String::new();
            let mut stderr = String::new();
            out.take(output_limit.saturating_add(1))
                .read_to_string(&mut stdout)?;
            err.take(output_limit.saturating_add(1))
                .read_to_string(&mut stderr)?;
            Ok(Output {
                status,
                stdout,
                stderr,
            })
        },
    )
}

pub(crate) fn run_file<T>(
    command: &mut Command,
    directory: &Path,
    timeout: Duration,
    output_limit: u64,
    mut progress: impl FnMut(u64) -> Result<()>,
    read: impl FnOnce(ExitStatus, &mut File, &mut File) -> Result<T>,
) -> Result<T> {
    if timeout.is_zero() || output_limit == 0 {
        return Err(Error::invalid(
            "tool timeout and output limit must be positive",
        ));
    }
    let (out_path, mut out) = capture_file(directory, "stdout")?;
    let (err_path, mut err) = match capture_file(directory, "stderr") {
        Ok(value) => value,
        Err(error) => {
            let _ = fs::remove_file(&out_path);
            return Err(error);
        }
    };
    let result = (|| {
        command
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(err.try_clone()?);
        command
            .env("TMPDIR", directory)
            .env("TEMP", directory)
            .env("TMP", directory);
        os::prepare_group(command);
        let child = command.spawn().map_err(|error| {
            Error::new(
                if error.kind() == std::io::ErrorKind::NotFound {
                    ErrorKind::MissingTool
                } else {
                    ErrorKind::Io
                },
                error.to_string(),
            )
        })?;
        #[cfg(windows)]
        let job = match os::WindowsJob::assign_and_resume(&child) {
            Ok(job) => job,
            Err(error) => {
                let mut child = child;
                let _ = child.kill();
                return Err(error);
            }
        };
        let mut child = ChildGuard {
            child,
            exited: false,
            #[cfg(windows)]
            job,
        };
        let started = Instant::now();
        let status = loop {
            let produced = out.metadata()?.len().saturating_add(err.metadata()?.len());
            progress(produced)?;
            let too_large = produced > output_limit;
            if too_large || started.elapsed() >= timeout {
                return Err(Error::new(
                    if too_large {
                        ErrorKind::LimitExceeded
                    } else {
                        ErrorKind::Timeout
                    },
                    "tool exceeded its output or time budget",
                ));
            }
            if let Some(status) = child.poll()? {
                break status;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        if out.metadata()?.len().saturating_add(err.metadata()?.len()) > output_limit {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "tool output exceeds budget",
            ));
        }
        out.seek(SeekFrom::Start(0))?;
        err.seek(SeekFrom::Start(0))?;
        read(status, &mut out, &mut err)
    })();
    let _ = fs::remove_file(out_path);
    let _ = fs::remove_file(err_path);
    result
}

pub fn require_success(output: Output) -> Result<Output> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(Error::new(
            ErrorKind::CollectorFailure,
            format!(
                "tool exited {}\nstdout: {}\nstderr: {}",
                output.status, output.stdout, output.stderr
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_reaps_a_running_tool_and_cleans_its_output() {
        const CHILD: &str = "HUNIN_TEST_WAITING_COMPILER";
        if let Some(path) = std::env::var_os(CHILD) {
            fs::write(path, "started").unwrap();
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "tools::tests::cancellation_reaps_a_running_tool_and_cleans_its_output",
            ])
            .env(CHILD, &marker);
        let stop = AtomicBool::new(false);
        let outcome = std::thread::scope(|scope| {
            let running = scope.spawn(|| {
                run_cancellable(
                    &mut command,
                    dir.path(),
                    Duration::from_secs(20),
                    4096,
                    Some(&stop),
                )
            });
            while !marker.is_file() && !running.is_finished() {
                std::thread::sleep(Duration::from_millis(5));
            }
            stop.store(true, Ordering::Release);
            running.join().unwrap()
        });
        assert_eq!(outcome.unwrap_err().message, "owner cancelled preparation");
        fs::remove_file(marker).unwrap();
        assert!(dir.path().read_dir().unwrap().next().is_none());
    }

    #[test]
    fn cancelled_tool_never_starts_or_creates_scratch() {
        let root = tempfile::tempdir().unwrap();
        let result = run_cancellable(
            &mut Command::new("no-such-compiler"),
            root.path(),
            Duration::from_secs(5),
            1024,
            Some(&AtomicBool::new(true)),
        );
        assert_eq!(result.unwrap_err().message, "owner cancelled preparation");
        assert!(root.path().read_dir().unwrap().next().is_none());
    }
}
