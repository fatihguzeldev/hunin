use super::{Frame, Image, Language, Profile, SourceLocation};
use crate::process::{Error, ErrorKind, ProcessInstance, Result, validate_pid};
use std::{
    collections::BTreeMap,
    mem,
    path::{Path, PathBuf},
    ptr,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::{
            Diagnostics::{Debug::*, Etw::*, ToolHelp::*},
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        },
    },
    core::GUID,
};
const PROCESS: GUID = GUID::from_u128(0x3d6fa8d0_fe05_11d0_9dda_00c04fd7ba7c);
const THREAD: GUID = GUID::from_u128(0x3d6fa8d1_fe05_11d0_9dda_00c04fd7ba7c);
// Microsoft-Windows-Kernel-Process, ImageLoad (5) and ImageUnload (6).
const KERNEL_PROCESS: GUID = GUID::from_u128(0x22fb2cd6_0e7b_422b_a0c7_2fad1fd0e716);
const IMAGE_KEYWORD: u64 = 0x40;
const IMAGE: GUID = GUID::from_u128(0x2cb15d1d_5fc1_11d2_abe1_00a0c911f518);
const PERF_INFO: GUID = GUID::from_u128(0xce1dbfb4_137e_4da6_87b0_3f59aa102cbc);
const STACK_WALK: GUID = GUID::from_u128(0xdef2fe46_7bd6_4b80_bd94_f57fe20d0ce3);
fn wide(value: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().chain(Some(0)).collect()
}
fn win_error(code: u32, action: &str) -> Error {
    Error::new(
        if code == ERROR_ACCESS_DENIED || code == ERROR_PRIVILEGE_NOT_HELD {
            ErrorKind::AccessDenied
        } else {
            ErrorKind::CollectorFailure
        },
        format!(
            "{action}: {}",
            std::io::Error::from_raw_os_error(code as i32)
        ),
    )
}
fn equal(a: GUID, b: GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}
fn guid(guid: GUID) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        guid.data1,
        guid.data2,
        guid.data3,
        guid.data4[0],
        guid.data4[1],
        guid.data4[2],
        guid.data4[3],
        guid.data4[4],
        guid.data4[5],
        guid.data4[6],
        guid.data4[7]
    )
}

pub struct EtwRecording {
    handle: CONTROLTRACE_HANDLE,
    properties: Vec<u64>,
    pub path: PathBuf,
    pub target: ProcessInstance,
    start: Instant,
    closed: bool,
    modules: Modules,
}
impl EtwRecording {
    pub fn start(target: &ProcessInstance, directory: &Path) -> Result<Self> {
        Self::arm(target, directory, false)
    }
    pub(super) fn start_suspended(target: &ProcessInstance, directory: &Path) -> Result<Self> {
        Self::arm(target, directory, true)
    }
    fn arm(target: &ProcessInstance, directory: &Path, suspended: bool) -> Result<Self> {
        validate_pid(target.pid)?;
        // Parent discovery enumerates the machine and is not part of instance identity.
        let observed = crate::os::inspect_identity(target.pid)?;
        if !target.same_instance(&observed) {
            return Err(Error::new(ErrorKind::InstanceChanged, "etw target changed"));
        }
        let id =
            hunin_core::project::Project::new_id().map_err(|e| Error::invalid(e.to_string()))?;
        let name = wide(std::ffi::OsStr::new(&format!("hunin-native-{id}")));
        let path = directory.join(format!("native-{id}.etl"));
        if path.exists() {
            return Err(Error::invalid("etw output already exists"));
        }
        let filename = wide(path.as_os_str());
        let base = mem::size_of::<EVENT_TRACE_PROPERTIES>();
        let length = base + (name.len() + filename.len()) * 2;
        let mut storage = vec![0u64; length.div_ceil(8)];
        let properties = storage.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>();
        unsafe {
            let p = &mut *properties;
            p.Wnode.BufferSize = (storage.len() * 8) as u32;
            p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            p.Wnode.ClientContext = 1;
            p.Wnode.Guid = GUID::from_u128(
                u128::from_str_radix(&id, 16).map_err(|_| Error::invalid("invalid trace uuid"))?,
            );
            p.BufferSize = 64;
            p.MinimumBuffers = 16;
            p.MaximumBuffers = 64;
            p.MaximumFileSize = 256;
            p.LogFileMode = EVENT_TRACE_FILE_MODE_SEQUENTIAL | EVENT_TRACE_SYSTEM_LOGGER_MODE;
            p.FlushTimer = 1;
            // System configuration rundown is unrelated to the requested process.
            p.EnableFlags = EVENT_TRACE_FLAG_NO_SYSCONFIG
                | EVENT_TRACE_FLAG_PROFILE
                | EVENT_TRACE_FLAG_PROCESS
                | EVENT_TRACE_FLAG_THREAD;
            if !suspended {
                p.EnableFlags |= EVENT_TRACE_FLAG_IMAGE_LOAD;
            }
            p.LoggerNameOffset = base as u32;
            p.LogFileNameOffset = (base + name.len() * 2) as u32;
            ptr::copy_nonoverlapping(
                name.as_ptr(),
                storage.as_mut_ptr().cast::<u8>().add(base).cast::<u16>(),
                name.len(),
            );
            ptr::copy_nonoverlapping(
                filename.as_ptr(),
                storage
                    .as_mut_ptr()
                    .cast::<u8>()
                    .add(base + name.len() * 2)
                    .cast::<u16>(),
                filename.len(),
            );
        }
        let mut handle: CONTROLTRACE_HANDLE = unsafe { mem::zeroed() };
        let status = unsafe { StartTraceW(&mut handle, name.as_ptr(), properties) };
        if status != 0 {
            return Err(win_error(status, "StartTraceW"));
        }
        let mut recording = Self {
            handle,
            properties: storage,
            path,
            target: target.clone(),
            start: Instant::now(),
            closed: false,
            modules: Modules::default(),
        };
        if let Err(error) = recording.configure(&observed, suspended) {
            recording.stop_session()?;
            return Err(error);
        }
        Ok(recording)
    }
    fn configure(&mut self, observed: &ProcessInstance, suspended: bool) -> Result<()> {
        let handle = self.handle;
        if suspended {
            // A new child has not run its loader. Observe its live image events
            // before resume, avoiding a system-wide image rundown at both ends.
            let status = unsafe {
                EnableTraceEx2(
                    handle,
                    &KERNEL_PROCESS,
                    EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                    TRACE_LEVEL_INFORMATION as u8,
                    IMAGE_KEYWORD,
                    0,
                    2000,
                    ptr::null(),
                )
            };
            if status != ERROR_SUCCESS {
                return Err(win_error(status, "enable image lifetime events"));
            }
        }
        let mut event = CLASSIC_EVENT_ID {
            EventGuid: PERF_INFO,
            Type: 46,
            Reserved: [0; 7],
        };
        let status = unsafe {
            TraceSetInformation(
                handle,
                TraceStackTracingInfo,
                (&mut event as *mut CLASSIC_EVENT_ID).cast(),
                mem::size_of_val(&event) as u32,
            )
        };
        if status != 0 {
            return Err(win_error(status, "enable sampled-profile stacks"));
        }
        // Enable lifetime events before enumerating modules to close the
        // snapshot-to-trace gap. Do not bind samples taken during enumeration.
        self.modules = if suspended {
            pending_main(observed, true)?
        } else {
            modules(observed)?
        };
        let mut qpc = 0;
        if unsafe { QueryPerformanceCounter(&mut qpc) } == 0 || qpc <= 0 {
            return Err(Error::new(
                ErrorKind::CollectorFailure,
                "module snapshot clock unavailable",
            ));
        }
        self.modules.after = qpc as u64;
        if !self
            .target
            .same_instance(&crate::os::inspect_identity(self.target.pid)?)
        {
            return Err(Error::new(
                ErrorKind::InstanceChanged,
                "etw target changed while arming",
            ));
        }
        Ok(())
    }
    pub(super) fn stop_session(&mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        let status = unsafe {
            ControlTraceW(
                self.handle,
                ptr::null(),
                self.properties.as_mut_ptr().cast(),
                EVENT_TRACE_CONTROL_STOP,
            )
        };
        if status != 0 {
            return Err(Error::new(
                ErrorKind::CleanupPending,
                format!(
                    "stop owned etw session for {}: {}",
                    self.path.display(),
                    std::io::Error::from_raw_os_error(status as i32)
                ),
            ));
        }
        self.closed = true;
        Ok(())
    }
    pub fn stop(mut self, language: Language) -> Result<Profile> {
        let stopping = Instant::now();
        self.stop_session()?;
        let stopped = Instant::now();
        let recording_elapsed = self.start.elapsed();
        let properties = unsafe { &*self.properties.as_ptr().cast::<EVENT_TRACE_PROPERTIES>() };
        let mut profile = extract(
            &self.path,
            &self.target,
            language,
            mem::take(&mut self.modules),
            Duration::from_secs(30),
            properties.EventsLost > 0 || properties.LogBuffersLost > 0,
        )?;
        profile.metadata["etw_stop_ns"] =
            (stopped.duration_since(stopping).as_nanos() as u64).into();
        profile.metadata["etl_import_ns"] = (stopped.elapsed().as_nanos() as u64).into();
        profile.metadata["recording_elapsed_ns"] =
            serde_json::json!(recording_elapsed.as_nanos().min(u64::MAX as u128) as u64);
        profile.metadata["etw_events_lost"] = properties.EventsLost.into();
        profile.metadata["etw_log_buffers_lost"] = properties.LogBuffersLost.into();
        if properties.EventsLost > 0 || properties.LogBuffersLost > 0 {
            profile
                .issues
                .push("etw recording reports lost events or buffers".into());
        }
        Ok(profile)
    }
}
impl Drop for EtwRecording {
    fn drop(&mut self) {
        let _ = self.stop_session();
    }
}

#[derive(Default)]
struct Modules {
    images: Vec<Image>,
    after: u64,
    pending: Option<(String, Image)>,
    suspended: bool,
}

fn pe_image(path: PathBuf, load_address: u64, end_address: Option<u64>) -> Image {
    let identity = super::symbols::pe_pdb_identity(&path)
        .map(|v| v.0)
        .unwrap_or_default();
    Image {
        path,
        architecture: "x86_64".into(),
        identity_kind: "pe_codeview_guid_age".into(),
        identity,
        load_address,
        file_offset: 0,
        mapped_virtual_address: None,
        end_address,
    }
}

// A suspended process does not yet have an initialized loader list. Capture
// the executable identity from the verified process, never from a trace path.
fn pending_main(target: &ProcessInstance, suspended: bool) -> Result<Modules> {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_NATIVE, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    let path = target
        .executable
        .clone()
        .ok_or_else(|| Error::invalid("missing main image path"))?;
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, target.pid) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_NATIVE,
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    let error = std::io::Error::last_os_error();
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 {
        return Err(error.into());
    }
    let name = String::from_utf16(&buffer[..length as usize])
        .map_err(|_| Error::invalid("invalid native image name"))?;
    Ok(Modules {
        pending: Some((name, pe_image(path, 0, None))),
        suspended,
        ..Modules::default()
    })
}

fn modules(target: &ProcessInstance) -> Result<Modules> {
    let pid = target.pid;
    let snapshot =
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
    if snapshot == INVALID_HANDLE_VALUE {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_PARTIAL_COPY as i32) {
            return pending_main(target, false);
        }
        return Err(error.into());
    }
    let result = (|| {
        let mut entry: MODULEENTRY32W = unsafe { mem::zeroed() };
        entry.dwSize = mem::size_of_val(&entry) as u32;
        let mut yes = unsafe { Module32FirstW(snapshot, &mut entry) };
        let mut images = Vec::new();
        while yes != 0 {
            let path = PathBuf::from(String::from_utf16_lossy(
                &entry.szExePath[..entry
                    .szExePath
                    .iter()
                    .position(|&n| n == 0)
                    .unwrap_or(entry.szExePath.len())],
            ));
            let base = entry.modBaseAddr as u64;
            images.push(pe_image(
                path,
                base,
                base.checked_add(entry.modBaseSize as u64)
                    .and_then(|v| v.checked_sub(1)),
            ));
            if images.len() > 100000 {
                return Err(Error::new(
                    ErrorKind::LimitExceeded,
                    "too many loaded modules",
                ));
            }
            yes = unsafe { Module32NextW(snapshot, &mut entry) };
        }
        let code = unsafe { GetLastError() };
        if code != ERROR_NO_MORE_FILES {
            return Err(win_error(code, "module discovery"));
        }
        if images.is_empty() {
            return pending_main(target, false);
        }
        Ok(Modules {
            images,
            ..Modules::default()
        })
    })();
    unsafe {
        CloseHandle(snapshot);
    }
    result
}

struct Consumer {
    target: u32,
    frequency: u64,
    profile: Profile,
    stacks: super::etw::stacks::Index,
    threads: BTreeMap<u32, u32>,
    error: Option<Error>,
    deadline: Instant,
    maximum_bytes: usize,
    bytes: usize,
}
unsafe extern "system" fn buffer_callback(log: *mut EVENT_TRACE_LOGFILEW) -> u32 {
    let consumer = unsafe { &mut *((*log).Context.cast::<Consumer>()) };
    if consumer.deadline <= Instant::now() || consumer.error.is_some() {
        if consumer.error.is_none() {
            consumer.error = Some(Error::new(
                ErrorKind::Timeout,
                "etl extraction deadline exceeded",
            ));
        }
        0
    } else {
        1
    }
}
unsafe extern "system" fn event_callback(raw: *mut EVENT_RECORD) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let event = unsafe { &*raw };
        let consumer = unsafe { &mut *(event.UserContext.cast::<Consumer>()) };
        if consumer.error.is_some() {
            return;
        }
        if let Err(error) = consume(event, consumer) {
            consumer.error = Some(error);
        }
    }));
    if result.is_err() {
        let event = unsafe { &*raw };
        unsafe { &mut *(event.UserContext.cast::<Consumer>()) }.error = Some(Error::new(
            ErrorKind::CollectorFailure,
            "etl event decoder panicked",
        ));
    }
}
fn consume(event: &EVENT_RECORD, state: &mut Consumer) -> Result<()> {
    let header = &event.EventHeader;
    let opcode = header.EventDescriptor.Opcode;
    let version = header.EventDescriptor.Version;
    let width = if header.Flags & EVENT_HEADER_FLAG_32_BIT_HEADER as u16 != 0 {
        4
    } else {
        8
    };
    let data = if event.UserDataLength == 0 {
        &[][..]
    } else {
        if event.UserData.is_null() {
            return Err(Error::invalid("etw payload pointer is null"));
        }
        unsafe {
            std::slice::from_raw_parts(event.UserData.cast::<u8>(), event.UserDataLength as usize)
        }
    };
    state.bytes = state
        .bytes
        .checked_add(data.len() + 256)
        .ok_or_else(|| Error::invalid("etw extraction size overflow"))?;
    if state.bytes > state.maximum_bytes {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "etl extraction exceeds 64 mib budget",
        ));
    }
    if equal(header.ProviderId, STACK_WALK) && opcode == 32 {
        if let Some(stack) = super::etw::target_stack_event(data, width, version, state.target)? {
            state.stacks.insert(stack, width);
        }
        return Ok(());
    }
    if equal(header.ProviderId, PERF_INFO) && opcode == 46 {
        let sample = super::etw::profile_event(data, width, version)?;
        if header.TimeStamp < 0 {
            return Err(Error::invalid("negative qpc event timestamp"));
        }
        let pid = state
            .threads
            .get(&sample.thread_id)
            .copied()
            .unwrap_or(header.ProcessId);
        if pid != state.target {
            return Ok(());
        }
        let timestamp = header.TimeStamp as u64;
        state.profile.samples.push(super::Sample {
            instruction_pointer: sample.instruction_pointer,
            producer_fields: serde_json::json!({"provider":guid(header.ProviderId),"opcode":opcode,"version":version,"pointer_width":width,"unused_count":sample.count}),
            process_id: pid,
            timestamp,
            thread_id: sample.thread_id as u64,
            cpu: None,
            weight: 1,
            weight_unit: "sample".into(),
            frames: Vec::new(),
        });
        return Ok(());
    }
    let thread = equal(header.ProviderId, THREAD);
    let image = equal(header.ProviderId, IMAGE);
    let id = header.EventDescriptor.Id;
    let manifest_image = equal(header.ProviderId, KERNEL_PROCESS) && matches!(id, 5 | 6);
    if thread || image || manifest_image || equal(header.ProviderId, PROCESS) {
        // Kernel events can run in another process context. Ask TDH for payload
        // ownership before decoding every field of a machine-wide rundown.
        let pid_name = if manifest_image {
            windows_sys::core::w!("ProcessID")
        } else {
            windows_sys::core::w!("ProcessId")
        };
        if let Some(pid) = tdh_u32(event, pid_name)
            && pid != state.target
        {
            if !thread {
                return Ok(());
            }
            if let Some(tid) = tdh_u32(event, windows_sys::core::w!("TThreadId")) {
                state.threads.remove(&tid);
                return Ok(());
            }
        }
        let provider = guid(header.ProviderId);
        let properties = tdh_fields(event)?;
        if thread
            && let (Some(tid), Some(pid)) = (
                properties
                    .get("TThreadId")
                    .or_else(|| properties.get("ThreadId"))
                    .and_then(|v| v.as_u64()),
                properties.get("ProcessId").and_then(|v| v.as_u64()),
            )
        {
            if opcode == 2 {
                state.threads.remove(&(tid as u32));
            } else {
                state.threads.insert(tid as u32, pid as u32);
            }
        }
        let pid = properties
            .get(if manifest_image {
                "ProcessID"
            } else {
                "ProcessId"
            })
            .and_then(|v| v.as_u64());
        if manifest_image && pid.is_none() {
            return Err(Error::invalid("missing image lifetime process id"));
        }
        if pid == Some(state.target as u64) {
            let events = state.profile.metadata["lifetime_events"]
                .as_array_mut()
                .unwrap();
            events.push(serde_json::json!({"provider":provider,"id":id,"opcode":opcode,"version":version,"timestamp":header.TimeStamp,"properties":properties}));
        }
    }
    Ok(())
}
fn tdh_u32(event: &EVENT_RECORD, name: windows_sys::core::PCWSTR) -> Option<u32> {
    let descriptor = PROPERTY_DATA_DESCRIPTOR {
        PropertyName: name as u64,
        ArrayIndex: u32::MAX,
        Reserved: 0,
    };
    let mut value = [0; 4];
    let status =
        unsafe { TdhGetProperty(event, 0, ptr::null(), 1, &descriptor, 4, value.as_mut_ptr()) };
    (status == ERROR_SUCCESS).then(|| u32::from_le_bytes(value))
}

fn bounded_wide(bytes: &[u8], offset: usize) -> Result<Vec<u16>> {
    if !offset.is_multiple_of(2) || offset >= bytes.len() {
        return Err(Error::invalid("invalid tdh string offset"));
    }
    let mut result = Vec::new();
    for pair in bytes[offset..].chunks_exact(2).take(32768) {
        let n = u16::from_le_bytes([pair[0], pair[1]]);
        result.push(n);
        if n == 0 {
            return Ok(result);
        }
    }
    Err(Error::invalid("unterminated tdh property name"))
}
fn tdh_fields(event: &EVENT_RECORD) -> Result<serde_json::Map<String, serde_json::Value>> {
    let mut size = 0;
    let status =
        unsafe { TdhGetEventInformation(event, 0, ptr::null(), ptr::null_mut(), &mut size) };
    if status != ERROR_INSUFFICIENT_BUFFER {
        return Err(win_error(status, "tdh schema size"));
    }
    if size as usize > 1024 * 1024 {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "tdh schema exceeds 1 mib",
        ));
    }
    let mut storage = vec![0u64; (size as usize).div_ceil(8)];
    let info = storage.as_mut_ptr().cast::<TRACE_EVENT_INFO>();
    let status = unsafe { TdhGetEventInformation(event, 0, ptr::null(), info, &mut size) };
    if status != 0 {
        return Err(win_error(status, "tdh schema"));
    }
    let info = unsafe { &*info };
    let bytes = unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), size as usize) };
    let offset = mem::offset_of!(TRACE_EVENT_INFO, EventPropertyInfoArray);
    let count = info.TopLevelPropertyCount as usize;
    if count > 256
        || offset
            .checked_add(count * mem::size_of::<EVENT_PROPERTY_INFO>())
            .is_none_or(|n| n > bytes.len())
    {
        return Err(Error::invalid("tdh property table exceeds bounds"));
    }
    let mut result = serde_json::Map::new();
    for i in 0..count {
        let property = unsafe {
            ptr::read_unaligned(
                bytes
                    .as_ptr()
                    .add(offset + i * mem::size_of::<EVENT_PROPERTY_INFO>())
                    .cast::<EVENT_PROPERTY_INFO>(),
            )
        };
        let name = bounded_wide(bytes, property.NameOffset as usize)?;
        let key = String::from_utf16_lossy(&name[..name.len() - 1]);
        let descriptor = PROPERTY_DATA_DESCRIPTOR {
            PropertyName: name.as_ptr() as u64,
            ArrayIndex: u32::MAX,
            Reserved: 0,
        };
        let mut length = 0;
        let status =
            unsafe { TdhGetPropertySize(event, 0, ptr::null(), 1, &descriptor, &mut length) };
        if status != 0 {
            return Err(win_error(status, "tdh property size"));
        }
        if length > 1024 * 1024 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "tdh property exceeds 1 mib",
            ));
        }
        let mut value = vec![0; length as usize];
        let status = unsafe {
            TdhGetProperty(
                event,
                0,
                ptr::null(),
                1,
                &descriptor,
                length,
                value.as_mut_ptr(),
            )
        };
        if status != 0 {
            return Err(win_error(status, "tdh property value"));
        }
        let kind = unsafe { property.Anonymous1.nonStructType.InType } as i32;
        let decoded = match (
            if property.Flags & PropertyStruct != 0 {
                -1
            } else {
                kind
            },
            value.len(),
        ) {
            (TDH_INTYPE_UINT8, 1) => serde_json::json!(value[0]),
            (TDH_INTYPE_UINT16, 2) => {
                serde_json::json!(u16::from_le_bytes(value[..2].try_into().unwrap()))
            }
            (TDH_INTYPE_UINT32, 4) => {
                serde_json::json!(u32::from_le_bytes(value[..4].try_into().unwrap()))
            }
            (TDH_INTYPE_UINT64, 8) | (TDH_INTYPE_POINTER, 8) => {
                serde_json::json!(u64::from_le_bytes(value[..8].try_into().unwrap()))
            }
            (TDH_INTYPE_POINTER, 4) => {
                serde_json::json!(u32::from_le_bytes(value[..4].try_into().unwrap()))
            }
            (TDH_INTYPE_UNICODESTRING, _) => {
                if !value.len().is_multiple_of(2) {
                    return Err(Error::invalid("odd utf16 property"));
                }
                let words: Vec<u16> = value
                    .chunks_exact(2)
                    .map(|p| u16::from_le_bytes([p[0], p[1]]))
                    .take_while(|&n| n != 0)
                    .collect();
                serde_json::json!(String::from_utf16_lossy(&words))
            }
            _ => {
                serde_json::json!({"unsupported_in_type":kind,"flags":property.Flags,"bytes":value})
            }
        };
        result.insert(key, decoded);
    }
    Ok(result)
}

fn retain_etl_header(profile: &mut Profile, header: &TRACE_LOGFILE_HEADER) -> Result<()> {
    let details = unsafe { header.Anonymous2.Anonymous };
    if header.ReservedFlags != 1 || header.PerfFreq <= 0 {
        return Err(Error::new(
            ErrorKind::UnsupportedFormat,
            "etl requires qpc timestamps and a positive recorded frequency",
        ));
    }
    if details.PointerSize as usize != mem::size_of::<usize>() {
        return Err(Error::new(
            ErrorKind::UnsupportedFormat,
            "etl header pointer layout differs from this consumer",
        ));
    }
    profile.metadata["etl_header"] = serde_json::json!({"clock_type":header.ReservedFlags,"qpc_frequency":header.PerfFreq,"pointer_size":details.PointerSize,"events_lost":details.EventsLost,"buffers_lost":header.BuffersLost,"end_filetime":header.EndTime,"finalized":header.EndTime != 0,"loss_scope":"entire recording session; not selected-process loss"});
    if header.EndTime == 0 {
        profile.issues.push(
            "etl file was not finalized; retained observations do not establish complete coverage"
                .into(),
        );
    }
    if details.EventsLost > 0 || header.BuffersLost > 0 {
        profile
            .issues
            .push("etl header reports session-wide lost events or buffers".into());
    }
    Ok(())
}

pub fn import_etl(
    path: &Path,
    target: &ProcessInstance,
    language: Language,
    images: Vec<Image>,
    timeout: Duration,
) -> Result<Profile> {
    extract(
        path,
        target,
        language,
        Modules {
            images,
            ..Modules::default()
        },
        timeout,
        false,
    )
}

fn extract(
    path: &Path,
    target: &ProcessInstance,
    language: Language,
    modules: Modules,
    timeout: Duration,
    loss: bool,
) -> Result<Profile> {
    let Modules {
        images,
        after: snapshot_qpc,
        pending,
        suspended,
    } = modules;
    if std::fs::metadata(path)?.len() > 256 * 1024 * 1024 {
        return Err(Error::new(ErrorKind::LimitExceeded, "etl exceeds 256 mib"));
    }
    let mut name = wide(path.as_os_str());
    let mut log: EVENT_TRACE_LOGFILEW = unsafe { mem::zeroed() };
    log.LogFileName = name.as_mut_ptr();
    log.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
    log.Anonymous2.EventRecordCallback = Some(event_callback);
    log.BufferCallback = Some(buffer_callback);
    let mut frequency = 0i64;
    if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0 || frequency <= 0 {
        return Err(Error::new(
            ErrorKind::CollectorFailure,
            "qpc frequency unavailable",
        ));
    }
    let profile = Profile {
        schema: "windows.etw.sampled-profile.stackwalk.v2".into(),
        producer: "etw".into(),
        language,
        images,
        samples: Vec::new(),
        aggregates: Vec::new(),
        clock: Some(format!("windows.etl.qpc:{}", path.display())),
        ticks_per_second: frequency as u64,
        period: None,
        start: None,
        end: None,
        issues: Vec::new(),
        metadata: serde_json::json!({"lifetime_events":[],"timestamp_unit":"qpc_ticks","qpc_frequency":frequency,"sample_count_field":"documented unused payload field is retained in producer_fields.unused_count; weight is one sample, not cpu duration"}),
    };
    let mut consumer = Consumer {
        target: target.pid,
        frequency: frequency as u64,
        profile,
        stacks: Default::default(),
        threads: BTreeMap::new(),
        error: None,
        deadline: Instant::now() + timeout,
        maximum_bytes: 64 * 1024 * 1024,
        bytes: 0,
    };
    log.Context = (&mut consumer as *mut Consumer).cast();
    let handle = unsafe { OpenTraceW(&mut log) };
    if handle.Value == u64::MAX {
        return Err(std::io::Error::last_os_error().into());
    }
    if let Err(error) = retain_etl_header(&mut consumer.profile, &log.LogfileHeader) {
        unsafe {
            CloseTrace(handle);
        }
        return Err(error);
    }
    consumer.frequency = log.LogfileHeader.PerfFreq as u64;
    let status = unsafe { ProcessTrace(&handle, 1, ptr::null(), ptr::null()) };
    unsafe {
        CloseTrace(handle);
    }
    if let Some(error) = consumer.error {
        return Err(error);
    }
    if status != 0 {
        return Err(win_error(status, "ProcessTrace"));
    }
    if consumer.frequency == 0 {
        return Err(Error::invalid("etl declares zero qpc frequency"));
    }
    consumer.profile.metadata["qpc_frequency"] = consumer.frequency.into();
    consumer.profile.ticks_per_second = consumer.frequency;
    let header = &consumer.profile.metadata["etl_header"];
    let loss = loss
        || header["finalized"] != true
        || header["events_lost"] != 0
        || header["buffers_lost"] != 0;
    let process = guid(PROCESS);
    let image = guid(IMAGE);
    let events = consumer.profile.metadata["lifetime_events"]
        .as_array()
        .unwrap();
    let manifest = guid(KERNEL_PROCESS);
    let mut launch_load = None;
    let mut after = snapshot_qpc;
    if let Some((name, mut main)) = pending {
        if suspended {
            if let Some((index, time, base, end)) =
                super::etw::images::launch(events, &manifest, &name, snapshot_qpc)
            {
                main.load_address = base;
                main.end_address = Some(end);
                consumer.profile.images.push(main);
                launch_load = Some(index);
                after = time;
            } else {
                consumer
                    .profile
                    .issues
                    .push("missing or mismatched main executable load event".into());
            }
        } else {
            // DCStart identifies what was mapped at arm time. Windows reports
            // the same range as a Load when the primary thread starts running.
            let matching = |event: &&serde_json::Value| {
                event["provider"] == image && event["properties"]["FileName"] == name
            };
            let armed = events.iter().filter(matching).find(|e| {
                e["opcode"] == 3 && e["timestamp"].as_u64().is_some_and(|t| t <= snapshot_qpc)
            });
            if let Some((base, end)) =
                armed.and_then(|e| super::etw::images::range(&e["properties"]))
            {
                main.load_address = base;
                main.end_address = Some(end);
                consumer.profile.images.push(main);
                launch_load = events.iter().enumerate().find_map(|(index, event)| {
                    let time = event["timestamp"].as_u64()?;
                    if matching(&event)
                        && event["opcode"] == 10
                        && time > snapshot_qpc
                        && super::etw::images::range(&event["properties"]) == Some((base, end))
                    {
                        after = time;
                        Some(index)
                    } else {
                        None
                    }
                });
            } else {
                consumer
                    .profile
                    .issues
                    .push("no matching main image in etw startup rundown".into());
            }
        }
    }
    let mut snapshot = super::etw::images::Snapshot::new(&consumer.profile.images, after);
    for (index, event) in events.iter().enumerate() {
        if launch_load == Some(index) {
            continue;
        }
        let time = event["timestamp"]
            .as_u64()
            .ok_or_else(|| Error::invalid("invalid lifetime qpc"))?;
        let opcode = event["opcode"].as_u64();
        if (event["provider"] == image && matches!(opcode, Some(2 | 10)))
            || (event["provider"] == manifest && matches!(event["id"].as_u64(), Some(5 | 6)))
        {
            snapshot.change(time, super::etw::images::range(&event["properties"]));
        }
        if event["provider"] == process && matches!(opcode, Some(1 | 2)) {
            snapshot.process_end = snapshot.process_end.min(time);
        }
    }
    let before = consumer.profile.samples.len();
    consumer
        .profile
        .samples
        .retain(|s| s.timestamp < snapshot.process_end);
    if before != consumer.profile.samples.len() {
        consumer
            .profile
            .issues
            .push("samples at or after process exit or pid reuse excluded".into());
    }
    if suspended {
        consumer.profile.metadata["image_provider"] = "Microsoft-Windows-Kernel-Process".into();
    }
    consumer.profile.metadata["module_snapshot_qpc"] = snapshot_qpc.into();
    consumer.profile.metadata["image_bindings_after_qpc"] = after.into();
    consumer.profile.metadata["image_binding"]=if loss{
        "unbound after session-wide loss or incomplete recording"
    }else{
        "initial mapping after snapshot until first overlapping image load or unload, excluding equal QPC ticks"
    }.into();
    let mut multiplicity = BTreeMap::new();
    for sample in &consumer.profile.samples {
        *multiplicity
            .entry((sample.timestamp, sample.thread_id as u32))
            .or_insert(0usize) += 1;
    }
    let mut missing = 0;
    let mut kernel_only = 0;
    for sample in &mut consumer.profile.samples {
        let key = (sample.timestamp, sample.thread_id as u32);
        let unique = multiplicity[&key] == 1;
        let allow_split = unique && !loss && sample.producer_fields["pointer_width"] == 8;
        let walk = consumer
            .stacks
            .take(key, sample.instruction_pointer, allow_split)
            .filter(|_| unique);
        let addresses = if let Some((addresses, boundary)) = walk {
            if boundary != 0 {
                sample.producer_fields["user_fragment_start"] = boundary.into();
            } else if super::etw::stacks::kernel_only(&addresses) {
                kernel_only += 1;
                sample.producer_fields["kernel_fragment_only"] = true.into();
            }
            addresses
        } else {
            missing += 1;
            vec![sample.instruction_pointer]
        };
        for address in addresses {
            sample.frames.push(Frame {
                address,
                alternate_addresses: Vec::new(),
                addresses_truncated: false,
                image: if loss {
                    None
                } else {
                    snapshot.at(address, sample.timestamp)
                },
                function: None,
                reported_function: None,
                inline_sites: Vec::new(),
                source: None,
                resolution: "unresolved; source lookup requires a matching pe/pdb identity".into(),
            });
        }
    }
    consumer.profile.start = consumer.profile.samples.iter().map(|s| s.timestamp).min();
    consumer.profile.end = consumer.profile.samples.iter().map(|s| s.timestamp).max();
    let ambiguous_samples = multiplicity.values().filter(|&&count| count > 1).count();
    consumer.profile.metadata["ambiguous_sample_keys"] = ambiguous_samples.into();
    consumer.profile.metadata["ambiguous_stackwalk_count"] = consumer.stacks.ambiguous.into();
    consumer.profile.metadata["kernel_only_stackwalk_count"] = kernel_only.into();
    consumer.profile.metadata["joined_stackwalk_count"] = consumer.stacks.joined.into();
    consumer.profile.metadata["unmatched_stackwalk_count"] = consumer.stacks.unmatched().into();
    consumer.profile.metadata["missing_stackwalk_count"] = missing.into();
    if missing > 0 {
        consumer.profile.issues.push(format!("{missing} samples have missing or ambiguous stackwalks and retain only the sampled instruction"));
    }
    if consumer.profile.samples.is_empty() {
        return Err(Error::new(
            ErrorKind::CollectorFailure,
            "etl has no target sampled-profile events",
        ));
    }
    Ok(consumer.profile)
}

pub fn resolve_pdb(image: &Image, pdb: &Path, frames: &mut [Frame]) -> Result<()> {
    let selected_pdb = std::fs::canonicalize(pdb).map_err(|error| {
        Error::new(
            ErrorKind::SymbolMismatch,
            format!("selected pdb is unavailable: {error}"),
        )
    })?;
    if !selected_pdb.is_file() {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "selected pdb is not a file",
        ));
    }
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| Error::new(ErrorKind::CollectorFailure, "dbghelp lock poisoned"))?;
    let (identity, _) = super::symbols::pe_pdb_identity(&image.path)?;
    if identity != image.identity {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "pe codeview identity differs from recording",
        ));
    }
    let marker = Box::new(0u64);
    let process = (&*marker as *const u64) as HANDLE;
    let parent = pdb
        .parent()
        .ok_or_else(|| Error::invalid("pdb has no parent directory"))?;
    let search = wide(parent.as_os_str());
    let prior = unsafe { SymGetOptions() };
    unsafe {
        SymSetOptions(
            (prior & !SYMOPT_DEFERRED_LOADS)
                | SYMOPT_EXACT_SYMBOLS
                | SYMOPT_LOAD_LINES
                | SYMOPT_FAIL_CRITICAL_ERRORS
                | SYMOPT_NO_PROMPTS,
        );
    }
    if unsafe { SymInitializeW(process, search.as_ptr(), 0) } == 0 {
        let error = std::io::Error::last_os_error();
        unsafe {
            SymSetOptions(prior);
        }
        return Err(error.into());
    }
    struct Session(HANDLE, u32);
    impl Drop for Session {
        fn drop(&mut self) {
            unsafe {
                SymCleanup(self.0);
                SymSetOptions(self.1);
            }
        }
    }
    let _session = Session(process, prior);
    let path = wide(image.path.as_os_str());
    let base = unsafe {
        SymLoadModuleExW(
            process,
            ptr::null_mut(),
            path.as_ptr(),
            ptr::null(),
            image.load_address,
            0,
            ptr::null(),
            0,
        )
    };
    if base == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut module: IMAGEHLP_MODULEW64 = unsafe { mem::zeroed() };
    module.SizeOfStruct = mem::size_of_val(&module) as u32;
    if unsafe { SymGetModuleInfoW64(process, base, &mut module) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let loaded = PathBuf::from(String::from_utf16_lossy(
        &module.LoadedPdbName[..module
            .LoadedPdbName
            .iter()
            .position(|&n| n == 0)
            .unwrap_or(module.LoadedPdbName.len())],
    ));
    let identity = format!("{}:{}", guid(module.PdbSig70), module.PdbAge);
    let loaded_pdb = std::fs::canonicalize(loaded).map_err(|error| {
        Error::new(
            ErrorKind::SymbolMismatch,
            format!("loaded pdb is unavailable: {error}"),
        )
    })?;
    if module.PdbUnmatched != 0
        || module.DbgUnmatched != 0
        || identity != image.identity
        || loaded_pdb != selected_pdb
    {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "loaded pdb path/guid/age does not match explicitly selected debug artifact",
        ));
    }
    for frame in frames {
        if frame.address < image.load_address
            || image.end_address.is_none_or(|end| frame.address > end)
        {
            continue;
        }
        let mut storage = vec![0u64; (mem::size_of::<SYMBOL_INFOW>() + 4096).div_ceil(8)];
        let symbol = storage.as_mut_ptr().cast::<SYMBOL_INFOW>();
        unsafe {
            (*symbol).SizeOfStruct = mem::size_of::<SYMBOL_INFOW>() as u32;
            (*symbol).MaxNameLen = 2000;
        }
        let mut displacement = 0;
        if unsafe { SymFromAddrW(process, frame.address, &mut displacement, symbol) } != 0 {
            let count = unsafe { (*symbol).NameLen } as usize;
            if count > 2000 {
                return Err(Error::invalid("dbghelp name exceeds capacity"));
            }
            let name = unsafe { std::slice::from_raw_parts((*symbol).Name.as_ptr(), count) };
            frame.reported_function = Some(String::from_utf16_lossy(name));
            frame.function = frame.reported_function.clone();
        }
        let mut line: IMAGEHLP_LINEW64 = unsafe { mem::zeroed() };
        line.SizeOfStruct = mem::size_of_val(&line) as u32;
        let mut displacement = 0;
        if unsafe { SymGetLineFromAddrW64(process, frame.address, &mut displacement, &mut line) }
            != 0
            && line.LineNumber > 0
            && !line.FileName.is_null()
        {
            let mut len = 0;
            while len < 32768 && unsafe { *line.FileName.add(len) } != 0 {
                len += 1;
            }
            if len == 32768 {
                return Err(Error::invalid("dbghelp source filename exceeds bound"));
            }
            frame.source = Some(SourceLocation {
                file: String::from_utf16_lossy(unsafe {
                    std::slice::from_raw_parts(line.FileName, len)
                }),
                line: line.LineNumber,
                column: None,
            });
        }
        frame.resolution = if frame.source.is_some() {
            "matched_pe_pdb_guid_age"
        } else {
            "matched_build_no_source"
        }
        .into();
    }
    Ok(())
}

impl EtwRecording {
    pub fn definition(
        &self,
        id: &str,
        target: hunin_core::project::TargetRef,
    ) -> Result<hunin_core::records::SourceDefinition> {
        let mut frequency = 0i64;
        if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0 || frequency <= 0 {
            return Err(Error::new(
                ErrorKind::CollectorFailure,
                "qpc frequency unavailable",
            ));
        }
        let profile = Profile {
            schema: "windows.etw.sampled-profile.stackwalk.v2".into(),
            producer: "etw".into(),
            language: Language::C,
            images: self.modules.images.clone(),
            samples: Vec::new(),
            aggregates: Vec::new(),
            clock: Some(format!("windows.etl.qpc:{}", self.path.display())),
            ticks_per_second: frequency as u64,
            period: None,
            start: None,
            end: None,
            issues: Vec::new(),
            metadata: serde_json::json!({"client_context":1,"sample_scope":"selected process id and its threads; child process sources are separate","source_language":"caller binds the workload build; ETW does not infer source language","timestamp_unit":"qpc_ticks","qpc_frequency":frequency}),
        };
        let mut definition = profile.definition(id, target);
        definition.metadata["language"] = serde_json::Value::Null;
        definition.metadata["language_origin"] =
            "not inferred from ETW; caller run conditions identify the workload build".into();
        Ok(definition)
    }
}
pub fn resolve_pdb_profile(profile: &mut Profile, binary: &Path, pdb: &Path) -> Result<()> {
    use super::symbol_budget::{SymbolBudget, encoded_size};
    let mut budget = SymbolBudget::new(profile)?;
    let (identity, _) = super::symbols::pe_pdb_identity(binary)?;
    let indices: Vec<_> = profile
        .images
        .iter()
        .enumerate()
        .filter(|(_, image)| image.identity == identity)
        .map(|(i, _)| i)
        .collect();
    if indices.is_empty() {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "expected PE/PDB identity is absent from recorded modules",
        ));
    }
    let mut updates = BTreeMap::new();
    for image in indices {
        let mut unique = BTreeMap::new();
        for sample in &profile.samples {
            for frame in &sample.frames {
                if frame.image == Some(image) {
                    let fields = (
                        &frame.function,
                        &frame.reported_function,
                        &frame.source,
                        &frame.resolution,
                    );
                    let bytes = encoded_size(&fields)?;
                    let entry = unique
                        .entry(frame.address)
                        .or_insert_with(|| (frame.clone(), 0usize, 0usize));
                    entry.1 += 1;
                    entry.2 = entry
                        .2
                        .checked_add(bytes)
                        .ok_or_else(|| Error::invalid("symbol size overflow"))?;
                }
            }
        }
        let unique: Vec<_> = unique.into_iter().collect();
        for chunk in unique.chunks(1024) {
            let mut frames: Vec<_> = chunk
                .iter()
                .map(|(_, (frame, _, _))| frame.clone())
                .collect();
            resolve_pdb(&profile.images[image], pdb, &mut frames)?;
            for ((address, (_, repetitions, old_bytes)), frame) in chunk.iter().zip(frames) {
                let fields = (
                    &frame.function,
                    &frame.reported_function,
                    &frame.source,
                    &frame.resolution,
                );
                budget.replace_repeated(*old_bytes, &fields, *repetitions)?;
                updates.insert((image, *address), frame);
            }
        }
    }
    if updates.is_empty() {
        return Err(Error::new(
            ErrorKind::CollectorFailure,
            "no samples have an unambiguous mapping for this executable",
        ));
    }
    let mut metadata = profile.metadata.clone();
    if !metadata.is_object() {
        return Err(Error::invalid("expected capture metadata object"));
    }
    metadata["symbolizer"] = serde_json::json!({
        "method": "DbgHelp",
        "inline_call_chains": false
    });
    budget.replace(&profile.metadata, &metadata)?;
    for sample in &mut profile.samples {
        for frame in &mut sample.frames {
            if let Some(symbol) = frame
                .image
                .and_then(|image| updates.get(&(image, frame.address)))
            {
                frame.function = symbol.function.clone();
                frame.reported_function = symbol.reported_function.clone();
                frame.source = symbol.source.clone();
                frame.resolution = symbol.resolution.clone();
            }
        }
    }
    profile.metadata = metadata;
    Ok(())
}

#[cfg(test)]
mod header_tests {
    use super::*;
    #[test]
    fn raw_clock_loss_and_finalization_remain_interpretable() {
        let mut profile = Profile {
            schema: String::new(),
            producer: String::new(),
            language: Language::C,
            images: Vec::new(),
            samples: Vec::new(),
            aggregates: Vec::new(),
            clock: None,
            ticks_per_second: 1,
            period: None,
            start: None,
            end: None,
            issues: Vec::new(),
            metadata: serde_json::json!({}),
        };
        let mut header: TRACE_LOGFILE_HEADER = unsafe { mem::zeroed() };
        header.ReservedFlags = 1;
        header.PerfFreq = 10_000_000;
        header.EndTime = 1;
        header.Anonymous2.Anonymous.PointerSize = mem::size_of::<usize>() as u32;
        retain_etl_header(&mut profile, &header).unwrap();
        assert!(profile.issues.is_empty());
        header.EndTime = 0;
        header.BuffersLost = 2;
        header.Anonymous2.Anonymous.EventsLost = 3;
        retain_etl_header(&mut profile, &header).unwrap();
        assert_eq!(profile.metadata["etl_header"]["events_lost"], 3);
        assert_eq!(profile.metadata["etl_header"]["buffers_lost"], 2);
        assert_eq!(profile.metadata["etl_header"]["finalized"], false);
        assert_eq!(profile.issues.len(), 2);
        header.ReservedFlags = 2;
        assert!(retain_etl_header(&mut profile, &header).is_err());
        header.ReservedFlags = 1;
        header.PerfFreq = 0;
        assert!(retain_etl_header(&mut profile, &header).is_err());
        header.PerfFreq = -1;
        assert!(retain_etl_header(&mut profile, &header).is_err());
        header.PerfFreq = 10_000_000;
        header.Anonymous2.Anonymous.PointerSize = 0;
        assert!(retain_etl_header(&mut profile, &header).is_err());
    }
}
