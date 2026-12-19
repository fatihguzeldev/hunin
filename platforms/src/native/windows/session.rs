use super::{
    KERNEL_PROCESS, PERF_INFO, etl,
    modules::{self, Modules},
    wide, win_error,
};
use crate::native::{Language, Profile};
use crate::process::{Error, ErrorKind, ProcessInstance, Result, validate_pid};
use std::{
    mem,
    path::{Path, PathBuf},
    ptr,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::ERROR_SUCCESS,
        System::{Diagnostics::Etw::*, Performance::QueryPerformanceCounter},
    },
    core::GUID,
};

const IMAGE_KEYWORD: u64 = 0x40;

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
    pub(in crate::native) fn start_suspended(
        target: &ProcessInstance,
        directory: &Path,
    ) -> Result<Self> {
        Self::arm(target, directory, true)
    }
    fn arm(target: &ProcessInstance, directory: &Path, suspended: bool) -> Result<Self> {
        validate_pid(target.pid)?;
        // parent discovery enumerates the machine and is not part of instance identity.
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
        let available_mib = crate::capacity::usable_bytes(directory)? >> 20;
        if available_mib == 0 {
            return Err(Error::invalid("no etl space above the profile reserve"));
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
            // sequential etl is a producer-side disk allocation, independent
            // of how many target samples survive decoding.
            p.MaximumFileSize = available_mib.min(4096) as u32;
            p.LogFileMode = EVENT_TRACE_FILE_MODE_SEQUENTIAL | EVENT_TRACE_SYSTEM_LOGGER_MODE;
            p.FlushTimer = 1;
            // system configuration rundown is unrelated to the requested process.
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
            // a new child has not run its loader. observe its live image events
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
        // enable lifetime events before enumerating modules to close the
        // snapshot-to-trace gap. do not bind samples taken during enumeration.
        self.modules = if suspended {
            modules::pending_main(observed, true)?
        } else {
            modules::snapshot(observed)?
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
    pub(in crate::native) fn stop_session(&mut self) -> Result<()> {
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
    pub fn stop(self, language: Language) -> Result<Profile> {
        self.stop_streamed(language, None)?.into_profile()
    }
    pub fn stop_streamed(
        mut self,
        language: Language,
        stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<crate::native::Recording> {
        let stopping = Instant::now();
        self.stop_session()?;
        let stopped = Instant::now();
        let recording_elapsed = self.start.elapsed();
        let properties = unsafe { &*self.properties.as_ptr().cast::<EVENT_TRACE_PROPERTIES>() };
        let mut recording = etl::extract(
            &self.path,
            &self.target,
            language,
            mem::take(&mut self.modules),
            Duration::from_secs(30),
            properties.EventsLost > 0 || properties.LogBuffersLost > 0,
            stop,
        )?;
        let profile = &mut recording.profile;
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
        Ok(recording)
    }
}
impl Drop for EtwRecording {
    fn drop(&mut self) {
        let _ = self.stop_session();
    }
}

impl EtwRecording {
    pub fn definition(
        &self,
        id: &str,
        target: hunin_core::project::TargetRef,
    ) -> Result<hunin_core::records::SourceDefinition> {
        let mut profile = crate::native::etw::profile::new(
            &self.path,
            Language::C,
            self.modules.images.clone(),
            super::qpc_frequency()?,
        );
        profile.metadata["client_context"] = 1.into();
        profile.metadata["sample_scope"] =
            "selected process id and its threads; child process sources are separate".into();
        profile.metadata["source_language"] =
            "caller binds the workload build; ETW does not infer source language".into();
        let mut definition = profile.definition(id, target);
        definition.metadata["language"] = serde_json::Value::Null;
        definition.metadata["language_origin"] =
            "not inferred from ETW; caller run conditions identify the workload build".into();
        Ok(definition)
    }
}
