pub(crate) mod disk;
pub(crate) mod host;
pub(crate) mod nettop;
pub(crate) mod sockets;
pub(crate) mod unwind;
pub(crate) mod vm;
use super::*;
use std::{io, mem, sync::OnceLock};

pub const RESIDENT: &str = "macos.rusage_info_v4.resident_size";

fn bsd(pid: u32) -> Result<libc::proc_bsdinfo> {
    let mut info: libc::proc_bsdinfo = unsafe { mem::zeroed() };
    let size = mem::size_of_val(&info) as i32;
    // libproc fills exactly the struct belonging to the selected flavor.
    if unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::from_mut(&mut info).cast(),
            size,
        )
    } != size
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(info)
}
fn boot() -> Result<&'static str> {
    static BOOT: OnceLock<String> = OnceLock::new();
    if let Some(id) = BOOT.get() {
        return Ok(id);
    }
    let mut bytes = [0u8; 128];
    let mut n = bytes.len();
    if unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            bytes.as_mut_ptr().cast(),
            &mut n,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let id = std::str::from_utf8(&bytes[..n])?
        .trim_end_matches('\0')
        .to_owned();
    Ok(BOOT.get_or_init(|| id))
}
// Safety: T must be the integer-only ABI for this read-only sysctl. Validate
// the returned size before reading even if the kernel reports success.
unsafe fn sysctl<T>(name: &std::ffi::CStr) -> Result<T> {
    let mut value = mem::MaybeUninit::<T>::zeroed();
    let mut size = mem::size_of::<T>();
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(size == mem::size_of::<T>(), "unexpected sysctl result size");
    Ok(unsafe { value.assume_init() })
}

// mach_host_self grants an additional send right on each invocation.
#[allow(deprecated)]
fn with_host<T>(read: impl FnOnce(libc::host_t) -> Result<T>) -> Result<T> {
    unsafe extern "C" {
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
    }
    let port = unsafe { libc::mach_host_self() };
    ensure!(port != 0, "missing host port");
    let result = read(port);
    let released = unsafe { mach_port_deallocate(libc::mach_task_self(), port) };
    ensure!(released == 0, "failed to release host port ({released})");
    result
}

#[allow(deprecated)] // libSystem ABI used by libc and mach2 is identical.
pub fn sample(pid: u32) -> Result<Sample> {
    let first = bsd(pid)?;
    let mut usage: libc::rusage_info_v4 = unsafe { mem::zeroed() };
    if unsafe {
        libc::proc_pid_rusage(
            pid as i32,
            libc::RUSAGE_INFO_V4,
            std::ptr::from_mut(&mut usage).cast(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid as i32, path.as_mut_ptr().cast(), path.len() as u32) };
    if n <= 0 {
        return Err(io::Error::last_os_error().into());
    }
    let image = String::from_utf8_lossy(&path[..n as usize])
        .trim_end_matches('\0')
        .to_owned();
    let last = bsd(pid)?;
    ensure!(
        (
            first.pbi_start_tvsec,
            first.pbi_start_tvusec,
            first.pbi_comm
        ) == (last.pbi_start_tvsec, last.pbi_start_tvusec, last.pbi_comm),
        "process changed during acquisition"
    );
    let mut scale = libc::mach_timebase_info { numer: 0, denom: 0 };
    let code = unsafe { libc::mach_timebase_info(&mut scale) };
    ensure!(
        code == 0 && scale.numer > 0 && scale.denom > 0,
        "Mach clock scale unavailable"
    );
    let ns = |ticks: u64| (ticks as u128 * scale.numer as u128 / scale.denom as u128) as u64;
    Ok(Sample {
        instance: Instance {
            pid,
            parent: first.pbi_ppid,
            lifetime: format!(
                "{}:{}:{}:{}",
                boot()?,
                first.pbi_start_tvsec,
                first.pbi_start_tvusec,
                usage.ri_proc_start_abstime
            ),
            image,
            image_id: Some(usage.ri_uuid.iter().map(|b| format!("{b:02x}")).collect()),
        },
        user_ns: ns(usage.ri_user_time),
        kernel_ns: ns(usage.ri_system_time),
        resident: usage.ri_resident_size,
        native: json!({"provider":"proc_pid_rusage.v4","numer":scale.numer,"denom":scale.denom,"user_ticks":usage.ri_user_time,"kernel_ticks":usage.ri_system_time,
            "phys_footprint":usage.ri_phys_footprint,"diskio_bytesread":usage.ri_diskio_bytesread,"diskio_byteswritten":usage.ri_diskio_byteswritten,
            "wired_size":usage.ri_wired_size, "logical_writes":usage.ri_logical_writes,
            "lifetime_max_phys_footprint":usage.ri_lifetime_max_phys_footprint,"interval_max_phys_footprint":usage.ri_interval_max_phys_footprint,
            "interrupt_wakeups":usage.ri_interrupt_wkups,"package_idle_wakeups":usage.ri_pkg_idle_wkups,
            "runnable_ticks":usage.ri_runnable_time,"billed_system_ticks":usage.ri_billed_system_time,
            "serviced_system_ticks":usage.ri_serviced_system_time,
            "billed_energy_raw":usage.ri_billed_energy,"serviced_energy_raw":usage.ri_serviced_energy,
            "qos_ticks":{"default":usage.ri_cpu_time_qos_default,"maintenance":usage.ri_cpu_time_qos_maintenance,
              "background":usage.ri_cpu_time_qos_background,"utility":usage.ri_cpu_time_qos_utility,"legacy":usage.ri_cpu_time_qos_legacy,
              "user_initiated":usage.ri_cpu_time_qos_user_initiated,"user_interactive":usage.ri_cpu_time_qos_user_interactive},
            "children":{"user_ticks":usage.ri_child_user_time,"system_ticks":usage.ri_child_system_time,
                "pageins":usage.ri_child_pageins,"elapsed_ticks":usage.ri_child_elapsed_abstime,
                "interrupt_wakeups":usage.ri_child_interrupt_wkups,"package_idle_wakeups":usage.ri_child_pkg_idle_wkups},
            "pageins":usage.ri_pageins,"cycles_raw":usage.ri_cycles,"instructions_raw":usage.ri_instructions,"counter_coverage":"unknown"}),
    })
}
pub fn parents(expired: impl Fn() -> bool) -> Result<Vec<(u32, u32)>> {
    let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    ensure!(n > 0 && n < 1_000_000, "cannot enumerate processes");
    let mut ids = vec![0i32; n as usize + 512];
    let count = unsafe { libc::proc_listallpids(ids.as_mut_ptr().cast(), (ids.len() * 4) as i32) };
    ensure!(
        count >= 0 && (count as usize) < ids.len(),
        "process list changed during enumeration"
    );
    Ok(ids[..count as usize]
        .iter()
        .take_while(|_| !expired())
        .filter_map(|&id| {
            let pid = u32::try_from(id).ok().filter(|&id| id != 0)?;
            Some((pid, bsd(pid).ok()?.pbi_ppid))
        })
        .collect())
}

// PROC_PIDLISTTHREADS returns process-local thread handles. Their reuse
// cannot establish identity between observations.
pub fn threads(pid: u32) -> Result<Vec<Value>> {
    let mut handles = vec![0u64; 4096];
    let size = std::mem::size_of_val(handles.as_slice()) as i32;
    let n = unsafe { libc::proc_pidinfo(pid as i32, 6, 0, handles.as_mut_ptr().cast(), size) };
    ensure!(
        n > 0 && n < size && n % 8 == 0,
        "thread list unavailable or exceeds 4095 handles"
    );
    handles.truncate(n as usize / 8);
    handles.into_iter().map(|handle|{
        let mut t:libc::proc_threadinfo=unsafe{mem::zeroed()};
        let size=mem::size_of_val(&t) as i32;
        let n=unsafe{libc::proc_pidinfo(pid as i32,libc::PROC_PIDTHREADINFO,handle,std::ptr::from_mut(&mut t).cast(),size)};
        if n!=size{return Ok(json!({"kind":"event","name":"thread_unavailable","handle":handle,"reason":io::Error::last_os_error().to_string()}))}
        let name:Vec<_>=t.pth_name.iter().take_while(|&&b|b!=0).map(|&b|b as u8).collect();
        Ok(json!({"kind":"metric","name":"thread_cpu_time","value":t.pth_user_time+t.pth_system_time,"unit":"ns","quantity":"cumulative","user_ns":t.pth_user_time,"kernel_ns":t.pth_system_time,
            "handle":handle,"identity":"snapshot only","thread_name":String::from_utf8_lossy(&name),"run_state":t.pth_run_state,
            "sleep_seconds":t.pth_sleep_time,"priority":t.pth_curpri,"policy":t.pth_policy,"usage_raw":t.pth_cpu_usage}))
    }).collect()
}

pub(super) fn native_units() -> Value {
    json!({"native.phys_footprint":"bytes","native.wired_size":"bytes","native.diskio_bytesread":"bytes",
        "native.diskio_byteswritten":"bytes","native.lifetime_max_phys_footprint":"bytes","native.pageins":"count",
        "native.interval_max_phys_footprint":"bytes","native.package_idle_wakeups":"count","native.interrupt_wakeups":"count",
        "native.runnable_ticks":"mach ticks","native.user_ticks":"mach ticks","native.kernel_ticks":"mach ticks"})
}
