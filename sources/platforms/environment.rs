//! Snapshot the observer's operating environment without starting a profiler.
use serde_json::{Value, json};

#[cfg(target_os = "macos")]
pub fn details() -> Value {
    fn read(name: &std::ffi::CStr) -> Option<String> {
        let mut data = [0u8; 256];
        let mut len = data.len();
        // sysctl copies a bounded, NUL-terminated value into our caller-owned buffer.
        let rc = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                data.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return None;
        }
        std::ffi::CStr::from_bytes_until_nul(&data[..len])
            .ok()?
            .to_str()
            .ok()
            .map(str::to_owned)
    }
    json!({"version":read(c"kern.osproductversion"),"build":read(c"kern.osversion"),
        "kernel":read(c"kern.osrelease"),"model":read(c"hw.model"),"processor":read(c"machdep.cpu.brand_string")})
}

#[cfg(target_os = "linux")]
pub fn details() -> Value {
    use std::{fs, io::Read};
    fn read(path: &str) -> Option<String> {
        let mut text = String::new();
        fs::File::open(path)
            .ok()?
            .take(8192)
            .read_to_string(&mut text)
            .ok()?;
        Some(text.trim().to_owned())
    }
    let processor = read("/proc/cpuinfo").and_then(|info| {
        info.lines().find_map(|s| {
            let (key, value) = s.split_once(':')?;
            matches!(key.trim(), "model name" | "Hardware" | "CPU part")
                .then(|| value.trim().to_owned())
        })
    });
    json!({"kernel":read("/proc/sys/kernel/osrelease"),"build":read("/proc/sys/kernel/version"),
       "processor":processor,"perf_event_paranoid":read("/proc/sys/kernel/perf_event_paranoid"),
       "pid_namespace":fs::read_link("/proc/self/ns/pid").ok(),
       "mount_namespace":fs::read_link("/proc/self/ns/mnt").ok(),
       "docker_marker":std::path::Path::new("/.dockerenv").try_exists().ok(),
       "scope":"visible kernel, namespace and policy of the observer"})
}

#[cfg(windows)]
pub fn details() -> Value {
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
    }
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // The structure size is set before the call and no pointer escapes.
    if unsafe { RtlGetVersion(&mut info) } != 0 {
        return json!({"build":null});
    }
    json!({"version":format!("{}.{}",info.dwMajorVersion,info.dwMinorVersion),"build":info.dwBuildNumber,"provider":"RtlGetVersion"})
}
