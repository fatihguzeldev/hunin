//! host capacity for profile admission. a system limit is separate from current use.
use std::{io, path::Path};

#[cfg(target_os = "linux")]
pub fn memory_bytes() -> Option<u64> {
    let mem = std::fs::read_to_string("/proc/meminfo").ok()?;
    let total = mem
        .lines()
        .find_map(|line| {
            line.strip_prefix("MemTotal:")?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })?
        .checked_mul(1024)?;
    let mut limit = total;
    for name in [
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
    ] {
        if let Some(n) = std::fs::read_to_string(name)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
        {
            limit = limit.min(n);
        }
    }
    Some(limit)
}

#[cfg(target_os = "macos")]
pub fn memory_bytes() -> Option<u64> {
    let mut size = 0u64;
    let mut len = std::mem::size_of_val(&size);
    // safety: the output buffer holds exactly one hw.memsize value.
    let rc = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            std::ptr::addr_of_mut!(size).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && len == 8).then_some(size)
}

#[cfg(windows)]
pub fn memory_bytes() -> Option<u64> {
    use windows_sys::Win32::System::{JobObjects::*, SystemInformation::*};
    let mut state = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // safety: both fixed-size outputs have their documented byte lengths.
    if unsafe { GlobalMemoryStatusEx(&mut state) } == 0 {
        return None;
    }
    let mut limit = state.ullTotalPhys;
    let mut job = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    if unsafe {
        QueryInformationJobObject(
            std::ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            std::ptr::addr_of_mut!(job).cast(),
            std::mem::size_of_val(&job) as u32,
            std::ptr::null_mut(),
        )
    } != 0
    {
        let flags = job.BasicLimitInformation.LimitFlags;
        if flags & JOB_OBJECT_LIMIT_JOB_MEMORY != 0 {
            limit = limit.min(job.JobMemoryLimit as u64);
        }
        if flags & JOB_OBJECT_LIMIT_PROCESS_MEMORY != 0 {
            limit = limit.min(job.ProcessMemoryLimit as u64);
        }
    }
    Some(limit)
}

#[cfg(unix)]
pub fn volume_bytes(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut value = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // safety: the path is nul terminated and statvfs initializes value on success.
    if unsafe { libc::statvfs(name.as_ptr(), value.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let v = unsafe { value.assume_init() };
    let bytes = |blocks: u128| (blocks * u128::from(v.f_frsize)).min(u128::from(u64::MAX)) as u64;
    Ok((bytes(v.f_bavail.into()), bytes(v.f_blocks.into())))
}

#[cfg(windows)]
pub fn volume_bytes(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let (mut available, mut total) = (0, 0);
    // safety: the path stays alive and both output pointers are valid for the call.
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut available,
            &mut total,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((available, total))
}

#[test]
fn current_volume_and_host_are_measurable() {
    assert!(memory_bytes().is_some_and(|bytes| bytes > 0));
    let (available, total) = volume_bytes(&std::env::current_dir().unwrap()).unwrap();
    assert!(available <= total && total > 0);
}

pub fn check_space(path: &Path) -> io::Result<()> {
    usable_bytes(path).map(|_| ())
}

pub(crate) fn usable_bytes(path: &Path) -> io::Result<u64> {
    let (free, capacity) = volume_bytes(path)?;
    after_reserve(free, capacity)
}

fn after_reserve(free: u64, capacity: u64) -> io::Result<u64> {
    const MIB: u64 = 1 << 20;
    let floor = (capacity / 50).clamp(1024 * MIB, 8192 * MIB);
    if free <= floor {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            format!("profile storage below {} MiB reserve", floor / MIB),
        ));
    }
    Ok(free - floor)
}

#[test]
fn reserve_scales_with_the_volume_between_one_and_eight_gib() {
    let gib = 1 << 30;
    assert_eq!(
        after_reserve(gib, 16 * gib).unwrap_err().kind(),
        io::ErrorKind::StorageFull
    );
    assert_eq!(after_reserve(9 * gib, 100 * gib).unwrap(), 7 * gib);
    assert_eq!(after_reserve(9 * gib, 1024 * gib).unwrap(), gib);
}
