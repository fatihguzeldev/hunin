use super::*;
use std::mem;
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::{
            GetProcessIoCounters, GetProcessTimes, IO_COUNTERS, OpenProcess,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
            WaitForSingleObject,
        },
    },
};
pub const RESIDENT: &str = "windows.PROCESS_MEMORY_COUNTERS_EX.WorkingSetSize";
struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
fn open(pid: u32) -> Result<Handle> {
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    let handle = Handle(handle);
    ensure_live(handle.0)?;
    Ok(handle)
}
fn integer(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}
fn times(handle: HANDLE) -> Result<(u64, u64, u64)> {
    let mut creation: FILETIME = unsafe { mem::zeroed() };
    let mut exit: FILETIME = unsafe { mem::zeroed() };
    let mut kernel: FILETIME = unsafe { mem::zeroed() };
    let mut user: FILETIME = unsafe { mem::zeroed() };
    if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok((integer(creation), integer(user), integer(kernel)))
}
fn ensure_live(handle: HANDLE) -> Result<()> {
    ensure!(
        unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT,
        "cannot verify process lifetime"
    );
    Ok(())
}
pub fn sample(pid: u32) -> Result<Sample> {
    let handle = open(pid)?;
    let (creation, user, kernel) = times(handle.0)?;
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    if unsafe { QueryFullProcessImageNameW(handle.0, 0, path.as_mut_ptr(), &mut len) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let image = String::from_utf16_lossy(&path[..len as usize]);
    let parent = parents()?
        .into_iter()
        .find_map(|(p, ppid)| (pid == p).then_some(ppid))
        .unwrap_or(0);
    let mut memory: PROCESS_MEMORY_COUNTERS_EX = unsafe { mem::zeroed() };
    memory.cb = mem::size_of_val(&memory) as u32;
    if unsafe { GetProcessMemoryInfo(handle.0, std::ptr::from_mut(&mut memory).cast(), memory.cb) }
        == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut io: IO_COUNTERS = unsafe { mem::zeroed() };
    let counters = if unsafe { GetProcessIoCounters(handle.0, &mut io) } != 0 {
        json!({"ReadOperationCount":io.ReadOperationCount,"WriteOperationCount":io.WriteOperationCount,
          "OtherOperationCount":io.OtherOperationCount,"ReadTransferCount":io.ReadTransferCount,
          "WriteTransferCount":io.WriteTransferCount,"OtherTransferCount":io.OtherTransferCount})
    } else {
        json!({"unavailable":std::io::Error::last_os_error().to_string()})
    };
    ensure_live(handle.0)?;
    Ok(Sample {
        instance: Instance {
            pid,
            parent,
            image,
            image_id: None,
            lifetime: format!("filetime:{creation}"),
        },
        user_ns: user * 100,
        kernel_ns: kernel * 100,
        resident: memory.WorkingSetSize as u64,
        native: json!({"provider":"PROCESS_MEMORY_COUNTERS_EX","io":counters,"PagefileUsage":memory.PagefileUsage,
          "PeakPagefileUsage":memory.PeakPagefileUsage,"QuotaPagedPoolUsage":memory.QuotaPagedPoolUsage,
          "QuotaNonPagedPoolUsage":memory.QuotaNonPagedPoolUsage,"PrivateUsage":memory.PrivateUsage,"PageFaultCount":memory.PageFaultCount,"PeakWorkingSetSize":memory.PeakWorkingSetSize}),
    })
}
pub fn parents() -> Result<Vec<(u32, u32)>> {
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error().into());
    }
    let snapshot = Handle(raw);
    let mut entry: PROCESSENTRY32W = unsafe { mem::zeroed() };
    entry.dwSize = mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut result = Vec::new();
    let mut available = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    while available != 0 {
        if entry.th32ProcessID > 0 {
            result.push((entry.th32ProcessID, entry.th32ParentProcessID));
        }
        if result.len() > 1_000_000 {
            anyhow::bail!("process list exceeds bound");
        }
        available = unsafe { Process32NextW(snapshot.0, &mut entry) };
    }
    let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    if code != windows_sys::Win32::Foundation::ERROR_NO_MORE_FILES {
        return Err(std::io::Error::from_raw_os_error(code as i32).into());
    }
    Ok(result)
}

pub fn threads(pid: u32) -> Result<Vec<Value>> {
    use windows_sys::Win32::System::{
        Diagnostics::ToolHelp::{TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next},
        Threading::{
            GetProcessIdOfThread, GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
        },
    };
    let snapshot = Handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) });
    ensure!(snapshot.0 != INVALID_HANDLE_VALUE, "thread snapshot failed");
    let mut entry: THREADENTRY32 = unsafe { mem::zeroed() };
    entry.dwSize = mem::size_of_val(&entry) as u32;
    let mut available = unsafe { Thread32First(snapshot.0, &mut entry) };
    let mut rows = vec![];
    while available != 0 {
        if entry.th32OwnerProcessID == pid {
            ensure!(rows.len() < 4096, "thread limit exceeded");
            let tid = entry.th32ThreadID;
            let h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
            if h.is_null() {
                rows.push(json!({"kind":"event","name":"thread_unavailable","tid":tid}));
            } else {
                let thread = Handle(h);
                let mut times: [FILETIME; 4] = unsafe { mem::zeroed() };
                if unsafe { GetProcessIdOfThread(thread.0) } == pid
                    && unsafe {
                        GetThreadTimes(
                            thread.0,
                            &mut times[0],
                            &mut times[1],
                            &mut times[2],
                            &mut times[3],
                        )
                    } != 0
                {
                    let [born, _, kernel, user] = times.map(integer);
                    rows.push(json!({"kind":"metric","name":"thread_cpu_time","value":(user+kernel)*100,"unit":"ns","quantity":"cumulative","user_ns":user*100,"kernel_ns":kernel*100,
                        "worker":format!("{tid}:{born}"),"tid":tid,"creation_filetime":born,"priority":entry.tpBasePri}));
                } else {
                    rows.push(json!({"kind":"event","name":"thread_unavailable","tid":tid}));
                }
            }
        }
        available = unsafe { Thread32Next(snapshot.0, &mut entry) };
    }
    let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    ensure!(
        code == windows_sys::Win32::Foundation::ERROR_NO_MORE_FILES,
        "partial thread enumeration"
    );
    Ok(rows)
}

pub fn cycles(pid: u32) -> Result<u64> {
    let h = open(pid)?;
    let mut cycles = 0;
    if unsafe {
        windows_sys::Win32::System::WindowsProgramming::QueryProcessCycleTime(h.0, &mut cycles)
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    ensure_live(h.0)?;
    Ok(cycles)
}

pub(super) fn native_units() -> Value {
    json!({"native.PrivateUsage":"bytes","native.PageFaultCount":"count","native.PeakWorkingSetSize":"bytes",
        "native.io.ReadTransferCount":"bytes","native.io.WriteTransferCount":"bytes","native.io.OtherTransferCount":"bytes",
        "native.io.ReadOperationCount":"count","native.io.WriteOperationCount":"count","native.io.OtherOperationCount":"count"})
}
