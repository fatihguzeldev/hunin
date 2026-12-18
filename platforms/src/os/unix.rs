use crate::process::{
    Discovery, Error, ProcessInstance, Result, UnavailableTarget, inspect_process,
};
use std::{
    io,
    process::{Child, Command},
};

pub(crate) fn prepare_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

// keep the unreaped leader's pid reserved until its group has been stopped.
pub(crate) fn leader_exited(child: &Child) -> io::Result<bool> {
    let mut information: libc::siginfo_t = unsafe { std::mem::zeroed() };
    if unsafe {
        libc::waitid(
            libc::P_PID,
            child.id() as libc::id_t,
            &mut information,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }

    Ok(unsafe { information.si_pid() } != 0)
}

pub(crate) fn signal(child: &Child, group: bool, signal: i32) -> io::Result<()> {
    let pid = child.id() as i32;
    let target = if group { -pid } else { pid };
    if unsafe { libc::kill(target, signal) } != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error);
        }
    }
    Ok(())
}

pub(crate) fn stop_group(leader: &Child) -> Result<()> {
    let Err(error) = signal(leader, true, libc::SIGKILL) else {
        return Ok(());
    };
    let leader = leader.id();
    // darwin reports EPERM for a group whose sole remaining member is its unreaped leader.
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

pub(crate) fn discover() -> Result<Discovery> {
    let mut result = Discovery {
        processes: Vec::new(),
        unavailable: Vec::new(),
    };
    for pid in crate::os::pids()? {
        match inspect_process(pid) {
            Ok(process) => result.processes.push(process),
            Err(error) => result.unavailable.push(UnavailableTarget { pid, error }),
        }
    }
    Ok(result)
}

pub(crate) fn clock_identity(verified: &ProcessInstance) -> Result<String> {
    let boot = verified
        .boot_identity
        .as_deref()
        .ok_or_else(|| Error::invalid("missing boot identity"))?;
    Ok(format!("{}:{boot}", super::CLOCK))
}
