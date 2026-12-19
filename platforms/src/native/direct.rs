//! profile one host-selected command without requiring a workload protocol.
//! the wait result survives skipped collection, sampler loss and import errors.
use super::{Language, Profile, Recording};
use crate::{
    ProcessInstance, inspect_process,
    process::{
        Error, ErrorKind, Result,
        control::{LaunchedProcess, OwnedScope},
    },
};
use std::{
    path::Path,
    process::{Command, ExitStatus},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub struct Outcome<P = Profile> {
    pub status: ExitStatus,
    pub timed_out: bool,
    /// spawn through observing the application exit, excluding profile export.
    pub elapsed: Duration,
    pub instance: Option<ProcessInstance>,
    pub profile: Result<P>,
}

/// launch exactly once, with caller-selected standard streams. use inherited,
/// null or file streams. a pipe without a concurrent reader can block the child.
/// a collector failure never authorizes another execution.
pub fn run(
    command: &mut Command,
    language: Language,
    timeout: Duration,
    area: &Path,
    pdb: Option<&Path>,
) -> Result<Outcome> {
    run_with_exit(command, language, timeout, area, pdb, |_, _, _| {})
}

/// notify the owner after reaping the command, before importing the profile.
/// the callback must not block. the owner still finalizes the same capture.
pub fn run_with_exit(
    command: &mut Command,
    language: Language,
    timeout: Duration,
    area: &Path,
    pdb: Option<&Path>,
    exit: impl FnOnce(ExitStatus, bool, Duration),
) -> Result<Outcome> {
    let outcome = run_controlled(command, language, timeout, area, pdb, None, exit)?;
    Ok(Outcome {
        status: outcome.status,
        timed_out: outcome.timed_out,
        elapsed: outcome.elapsed,
        instance: outcome.instance,
        profile: outcome.profile.and_then(Recording::into_profile),
    })
}

/// the caller signals a stop. only the owner holding the child and collector
/// may act on it. a failed wait cannot establish that cleanup finished.
pub fn run_controlled(
    command: &mut Command,
    language: Language,
    timeout: Duration,
    area: &Path,
    pdb: Option<&Path>,
    stop: Option<&AtomicBool>,
    exit: impl FnOnce(ExitStatus, bool, Duration),
) -> Result<Outcome<Recording>> {
    let cancelled = || stop.is_some_and(|flag| flag.load(Ordering::Acquire));
    let executable = Path::new(command.get_program()).to_owned();
    if !executable.is_absolute()
        || !area.is_absolute()
        || timeout.is_zero()
        || Instant::now().checked_add(timeout).is_none()
    {
        return Err(Error::invalid(
            "expected absolute native paths and a valid positive timeout",
        ));
    }
    #[cfg(not(windows))]
    let _ = pdb;
    #[cfg(target_os = "macos")]
    let setup = super::macos::mach::Program::read(&executable).and_then(|program| {
        super::macos::mach::Launch::prepare(command).map(|launch| (program, launch))
    });
    #[cfg(target_os = "macos")]
    let prepared = setup.is_ok();
    let start = Instant::now();
    let mut instance = None;
    let mut startup = Duration::ZERO;
    let mut collector_arm = Duration::ZERO;
    #[cfg(target_os = "macos")]
    let mut handshake = Duration::ZERO;
    let launched = LaunchedProcess::spawn_controlled(
        command,
        OwnedScope::ProcessGroup,
        |pid| {
            #[cfg(not(target_os = "macos"))]
            {
                startup = start.elapsed();
            }
            let target = instance.insert(inspect_process(pid)?);
            #[cfg(target_os = "macos")]
            let collector = {
                let (program, launch) = setup?;
                let task = launch.accept(target.pid, start, timeout, stop, &mut startup)?;
                handshake = start.elapsed() - startup;
                program.arm(task, &executable, pid, language, area)
            };
            #[cfg(target_os = "linux")]
            let collector = super::perf::PerfCollector::stream(target, language, 250, 128, area);
            #[cfg(windows)]
            let collector = super::windows::EtwRecording::start_suspended(target, area);
            collector_arm = start.elapsed() - startup;
            #[cfg(target_os = "macos")]
            {
                collector_arm -= handshake;
            }
            collector
        },
        || !cancelled() && start.elapsed() < timeout,
    );
    #[cfg(target_os = "macos")]
    if prepared {
        command
            .env_remove("DYLD_HUNIN_LAUNCH")
            .env_remove("DYLD_INSERT_LIBRARIES");
    }
    let (mut child, collector) = launched?;
    #[cfg(not(windows))]
    let mut collector = collector;
    let arm = start.elapsed();
    let unconfirmed = |e: Error| {
        Error::new(
            ErrorKind::CleanupPending,
            format!("owned process wait: {e}"),
        )
    };
    #[cfg(unix)]
    let period = Duration::from_millis(4);
    #[cfg(unix)]
    let mut next = Instant::now() + period;
    let (status, timed_out) = loop {
        if let Some(status) = child.poll().map_err(unconfirmed)? {
            break (status, false);
        }
        let expired = start.elapsed() >= timeout;
        if cancelled() || expired {
            break (
                child
                    .cancel(Duration::from_millis(100), Duration::from_secs(2))
                    .map_err(unconfirmed)?,
                expired,
            );
        }
        #[cfg(windows)]
        {
            // etw runs independently. wake for control only when a route exists.
            let remaining = timeout.saturating_sub(start.elapsed());
            let wait = if stop.is_some() {
                remaining.min(Duration::from_millis(20))
            } else {
                remaining
            };
            match child.wait(wait) {
                Ok(status) => break (status, false),
                Err(e) if e.kind == ErrorKind::Timeout => continue,
                Err(e) => return Err(unconfirmed(e)),
            }
        }
        #[cfg(unix)]
        {
            let now = Instant::now();
            if now >= next {
                #[cfg(target_os = "macos")]
                if let Ok(recorder) = &mut collector
                    && let Err(error) = recorder.scan()
                {
                    collector = Err(error);
                }
                #[cfg(target_os = "linux")]
                if let Ok(recorder) = &mut collector
                    && let Err(error) = recorder.drain()
                {
                    collector = Err(error)
                }
                next += period;
                let finished = Instant::now();
                if next <= finished {
                    #[cfg(target_os = "macos")]
                    if let Ok(recorder) = &mut collector {
                        let overdue = finished.duration_since(next);
                        recorder
                            .missed_intervals(1 + (overdue.as_nanos() / period.as_nanos()) as u64);
                    }
                    next = finished + period;
                }
            }
            std::thread::sleep(
                next.saturating_duration_since(Instant::now())
                    .min(timeout.saturating_sub(start.elapsed())),
            );
        }
    };
    let elapsed = start.elapsed();
    exit(status, timed_out, elapsed);
    let after = Instant::now();
    #[cfg(target_os = "macos")]
    let profile = collector.and_then(|c| c.stop());
    #[cfg(target_os = "linux")]
    let profile = collector.and_then(|c| c.stop_streamed(stop));
    #[cfg(windows)]
    let profile = collector.and_then(|mut c| {
        if cancelled() {
            c.stop_session()?;
            return Err(Error::invalid("cancelled before ETW import"));
        }
        c.stop_streamed(language, stop)
    });
    let profile = profile.and_then(|mut recording| {
        if cancelled() {
            return Ok(recording);
        }
        let export = after.elapsed();
        recording.resolve(area, stop, |profile| {
            #[cfg(target_os = "macos")]
            {
                super::macos::resolve_mach_profile(profile, &executable, area)
            }
            #[cfg(target_os = "linux")]
            {
                super::symbols::resolve_elf_profile(profile, &executable, area)
            }
            #[cfg(windows)]
            match pdb {
                Some(path) => super::windows::resolve_pdb_profile(profile, &executable, path),
                None => {
                    profile.metadata["symbols"] =
                        serde_json::json!("no PDB supplied, addresses only");
                    Ok(())
                }
            }
        })?;
        #[cfg(target_os = "macos")]
        let boundary = "macos_helper_hello";
        #[cfg(target_os = "linux")]
        let boundary = "linux_post_spawn";
        #[cfg(windows)]
        let boundary = "windows_suspended";
        recording.profile.metadata["direct_launch"] = serde_json::json!({
            "startup_boundary":boundary,
            "startup_ns":startup.as_nanos().to_string(),
            "collector_arm_ns":collector_arm.as_nanos().to_string(),
            "spawn_through_arm_ns":arm.as_nanos().to_string(),
            "through_observed_exit_ns":elapsed.as_nanos().to_string(),
            "stop_import_ns":export.as_nanos().to_string(),
            "symbol_ns":after.elapsed().saturating_sub(export).as_nanos().to_string(),
            "scope":"owned root process, excluding descendants",
            "timed_out":timed_out
        });
        #[cfg(target_os = "macos")]
        {
            recording.profile.metadata["direct_launch"]["handshake_ns"] =
                handshake.as_nanos().to_string().into();
        }
        Ok(recording)
    });
    Ok(Outcome {
        status,
        timed_out,
        elapsed,
        instance,
        profile,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_before_spawn_never_issues_the_command() {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.arg("--list");
        let area = tempfile::tempdir().unwrap();
        let stop = AtomicBool::new(true);
        let result = run_controlled(
            &mut cmd,
            Language::Rust,
            Duration::from_secs(5),
            area.path(),
            None,
            Some(&stop),
            |_, _, _| panic!("unexpected application exit"),
        );
        assert!(matches!(result, Err(e) if e.message == "launch cancelled before spawn"));
    }
}
