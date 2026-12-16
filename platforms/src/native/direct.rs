//! Profile one host-selected command without requiring a workload protocol.
//! The wait result survives skipped collection, sampler loss and import errors.
use super::{
    Language, Profile,
    control::{LaunchedProcess, OwnedScope},
};
use crate::{
    ProcessInstance, inspect_process,
    process::{Error, Result},
};
use std::{
    path::Path,
    process::{Command, ExitStatus},
    time::{Duration, Instant},
};

pub struct Outcome {
    pub status: ExitStatus,
    pub timed_out: bool,
    /// Spawn through observing the application exit, excluding profile export.
    pub elapsed: Duration,
    pub instance: Option<ProcessInstance>,
    pub profile: Result<Profile>,
}

/// Launch exactly once, with caller-selected standard streams. Use inherited,
/// null or file streams. A pipe without a concurrent reader can block the child.
/// A collector failure never authorizes another execution.
pub fn run(
    command: &mut Command,
    language: Language,
    timeout: Duration,
    area: &Path,
    pdb: Option<&Path>,
) -> Result<Outcome> {
    run_with_exit(command, language, timeout, area, pdb, |_, _, _| {})
}

/// Notify the owner after reaping the command, before importing the profile.
/// The callback must not block. The owner still finalizes the same capture.
pub fn run_with_exit(
    command: &mut Command,
    language: Language,
    timeout: Duration,
    area: &Path,
    pdb: Option<&Path>,
    exit: impl FnOnce(ExitStatus, bool, Duration),
) -> Result<Outcome> {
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
    let setup = super::mach::Program::read(&executable)
        .and_then(|program| super::mach::Launch::prepare(command).map(|launch| (program, launch)));
    #[cfg(target_os = "macos")]
    let prepared = setup.is_ok();
    let start = Instant::now();
    let mut instance = None;
    let launched = LaunchedProcess::spawn(command, OwnedScope::ProcessGroup, |pid| {
        let target = instance.insert(inspect_process(pid)?);
        #[cfg(target_os = "macos")]
        {
            let (program, launch) = setup?;
            let task = launch.accept(target.pid, timeout.saturating_sub(start.elapsed()))?;
            program.arm(task, &executable, pid, language)
        }
        #[cfg(target_os = "linux")]
        {
            super::perf::PerfCollector::start(target, language, 250, 100_000, 128)
        }
        #[cfg(windows)]
        {
            super::windows::EtwRecording::start_suspended(target, area)
        }
    });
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
    // ETW collects independently. No sampler or ring needs periodic servicing.
    #[cfg(windows)]
    let (status, timed_out) = match child.wait(timeout.saturating_sub(arm)) {
        Ok(status) => (status, false),
        Err(e) if e.kind == crate::process::ErrorKind::Timeout => (
            child.cancel(Duration::from_millis(100), Duration::from_secs(2))?,
            true,
        ),
        Err(e) => return Err(e),
    };
    #[cfg(unix)]
    let period = Duration::from_millis(4);
    #[cfg(unix)]
    let mut next = Instant::now() + period;
    #[cfg(unix)]
    let (status, timed_out) = loop {
        if let Some(status) = child.poll()? {
            break (status, false);
        }
        if start.elapsed() >= timeout {
            break (
                child.cancel(Duration::from_millis(100), Duration::from_secs(2))?,
                true,
            );
        }
        let now = Instant::now();
        if now >= next {
            #[cfg(target_os = "macos")]
            if let Ok(recorder) = &mut collector {
                recorder.scan();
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
                    recorder.missed_intervals(1 + (overdue.as_nanos() / period.as_nanos()) as u64);
                }
                next = finished + period;
            }
        }
        std::thread::sleep(
            next.saturating_duration_since(Instant::now())
                .min(timeout.saturating_sub(start.elapsed())),
        );
    };
    let elapsed = start.elapsed();
    exit(status, timed_out, elapsed);
    let after = Instant::now();
    #[cfg(target_os = "macos")]
    let profile = collector.map(|c| c.stop());
    #[cfg(target_os = "linux")]
    let profile = collector.and_then(|c| c.stop());
    #[cfg(windows)]
    let profile = collector.and_then(|c| c.stop(language));
    let profile = profile.map(|mut profile| {
        let export = after.elapsed();
        #[cfg(target_os = "macos")]
        let resolved = super::macos::resolve_mach_profile(&mut profile, &executable, area);
        #[cfg(target_os = "linux")]
        let resolved = super::symbols::resolve_elf_profile(&mut profile, &executable, area);
        #[cfg(windows)]
        let resolved = match pdb {
            Some(path) => super::windows::resolve_pdb_profile(&mut profile, &executable, path),
            None => {
                profile.metadata["symbols"] = serde_json::json!("no PDB supplied, addresses only");
                Ok(())
            }
        };
        if let Err(error) = resolved {
            profile.issues.push(format!("symbol resolution: {error}"))
        }
        profile.metadata["direct_launch"] = serde_json::json!({
            "spawn_through_arm_ns":arm.as_nanos().to_string(),
            "through_observed_exit_ns":elapsed.as_nanos().to_string(),
            "stop_import_ns":export.as_nanos().to_string(),
            "symbol_ns":after.elapsed().saturating_sub(export).as_nanos().to_string(),
            "scope":"owned root process, excluding descendants",
            "timed_out":timed_out
        });
        profile
    });
    Ok(Outcome {
        status,
        timed_out,
        elapsed,
        instance,
        profile,
    })
}
