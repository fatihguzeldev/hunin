use crate::process::{Error, ErrorKind, Result};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::{
    io,
    process::{Child, Command},
    time::Duration,
};

/// keep the server's pipe endpoints out of detached workers. redirecting
/// a child's three standard handles alone leaves the original inheritable
/// handles open on windows, delaying eof until the last worker exits.
pub fn isolate_stdio() -> io::Result<()> {
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    for handle in [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ] {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // safety: these are borrowed standard handles of this process.
        // only the child-inheritance flag changes. ownership is unchanged.
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub(crate) fn prepare_group(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_SUSPENDED);
}

pub(crate) fn wait_child(child: &Child, remaining: Duration) -> Result<()> {
    use windows_sys::Win32::{
        Foundation::{WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{INFINITE, WaitForSingleObject},
    };
    // keep the wait finite even for durations larger than a DWORD.
    let ms = remaining
        .as_nanos()
        .div_ceil(1_000_000)
        .min(u128::from(INFINITE - 1)) as u32;
    // safety: the child owns this process handle for the whole wait.
    match unsafe { WaitForSingleObject(child.as_raw_handle(), ms) } {
        WAIT_OBJECT_0 | WAIT_TIMEOUT => (),
        WAIT_FAILED => return Err(std::io::Error::last_os_error().into()),
        _ => {
            return Err(Error::new(
                ErrorKind::CollectorFailure,
                "unexpected process wait state",
            ));
        }
    }

    Ok(())
}

// std::process::Child does not expose its primary thread on stable rust.
// inspect only the suspended child and keep its thread handle through arming.
fn suspended_thread(child: &Child) -> Result<OwnedHandle> {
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
    // safety: OpenThread returned a new owned handle.
    let thread = unsafe { OwnedHandle::from_raw_handle(raw) };
    if entry.ProcessId != child.id() || unsafe { GetProcessIdOfThread(raw) } != child.id() {
        return Err(Error::new(
            ErrorKind::InstanceChanged,
            "suspended thread owner changed",
        ));
    }
    Ok(thread)
}

pub(crate) struct WindowsJob(OwnedHandle);
impl WindowsJob {
    pub(crate) fn assign_and_resume(child: &Child) -> Result<Self> {
        Self::start(child, || (), || true).map(|(job, ())| job)
    }
    pub(crate) fn start<T>(
        child: &Child,
        arm: impl FnOnce() -> T,
        release: impl Fn() -> bool,
    ) -> Result<(Self, T)> {
        use windows_sys::Win32::System::{JobObjects::*, Threading::ResumeThread};
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        // safety: CreateJobObjectW returned a new, non-null handle.
        let job = Self(unsafe { OwnedHandle::from_raw_handle(raw) });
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
            // keep the primary thread suspended for the owner's cancellation.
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
        if unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0.as_raw_handle(), 1)
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
}
