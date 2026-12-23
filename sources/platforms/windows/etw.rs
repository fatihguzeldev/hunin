use super::{Instance, images};
use crate::stream::{Emit, Source, original};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    io, mem,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
};
use uuid::Uuid;
use windows_sys::{
    Win32::{
        Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS},
        System::{Diagnostics::Etw::*, Performance::QueryPerformanceCounter},
    },
    core::GUID,
};

pub(crate) struct Etw {
    handle: CONTROLTRACE_HANDLE,
    properties: Vec<u64>,
    path: PathBuf,
    closed: bool,
    bindings: Value,
    index: usize,
}

fn check(code: u32, operation: &str) -> Result<()> {
    if code == ERROR_SUCCESS {
        return Ok(());
    }
    Err(io::Error::from_raw_os_error(code as i32)).with_context(|| operation.to_owned())
}

fn qpc() -> Result<u64> {
    let mut qpc = 0;
    ensure!(
        unsafe { QueryPerformanceCounter(&mut qpc) } != 0 && qpc > 0,
        "missing module snapshot clock"
    );
    Ok(qpc as u64)
}

impl Etw {
    pub fn arm(
        sources: &mut [Source],
        dir: &Path,
        offers: &Value,
        reviewed: &Value,
    ) -> Result<Option<Self>> {
        let Some(index) = sources
            .iter()
            .position(|s| s.enabled && s.id == "windows.etw")
        else {
            return Ok(None);
        };
        let attempt = || {
            ensure!(
                offers[index]["pmc"] == reviewed[index]["pmc"],
                "ETW counter definitions changed before dispatch"
            );
            Self::start(index, dir, &offers[index])
        };
        match attempt() {
            Ok(session) => Ok(Some(session)),
            Err(error) => {
                let source = &mut sources[index];
                source.enabled = false;
                source.reject(format!("{error:#}"));
                if source.failed_required() {
                    return Err(error);
                }
                Ok(None)
            }
        }
    }

    fn start(index: usize, dir: &Path, offer: &Value) -> Result<Self> {
        let io = offer["etw_io"] == true;
        let id = Uuid::new_v4();
        let name = format!("hunin-{id}");
        let logger: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
        let path = dir.join("windows.etl");
        ensure!(!path.try_exists()?, "ETL output already exists");
        let filename: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        ensure!(
            filename.len() <= 1024 && !filename.contains(&(b'%' as u16)),
            "unsupported ETL file path"
        );
        // Reserve the documented maximum for both strings so ControlTraceW can
        // write its results into the same aligned allocation on shutdown.
        let base = mem::size_of::<EVENT_TRACE_PROPERTIES>();
        let mut storage = vec![0u64; (base + 4096).div_ceil(8)];
        let properties = storage.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>();
        unsafe {
            let p = &mut *properties;
            p.Wnode.BufferSize = (storage.len() * 8) as u32;
            p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            p.Wnode.ClientContext = 1;
            p.Wnode.Guid = GUID::from_u128(id.as_u128());
            p.BufferSize = 64;
            p.MinimumBuffers = 16;
            p.MaximumBuffers = 64;
            p.MaximumFileSize = 32;
            p.LogFileMode = EVENT_TRACE_FILE_MODE_SEQUENTIAL | EVENT_TRACE_SYSTEM_LOGGER_MODE;
            p.FlushTimer = 1;
            p.EnableFlags = EVENT_TRACE_FLAG_NO_SYSCONFIG
                | EVENT_TRACE_FLAG_PROFILE
                | EVENT_TRACE_FLAG_PROCESS
                | EVENT_TRACE_FLAG_THREAD
                | EVENT_TRACE_FLAG_IMAGE_LOAD
                | EVENT_TRACE_FLAG_CSWITCH
                | EVENT_TRACE_FLAG_DISPATCHER;
            if io {
                p.EnableFlags |= EVENT_TRACE_FLAG_DISK_IO
                    | EVENT_TRACE_FLAG_DISK_IO_INIT
                    | EVENT_TRACE_FLAG_DISK_FILE_IO
                    | EVENT_TRACE_FLAG_FILE_IO
                    | EVENT_TRACE_FLAG_FILE_IO_INIT
                    | EVENT_TRACE_FLAG_NETWORK_TCPIP;
            }
            p.LoggerNameOffset = base as u32;
            p.LogFileNameOffset = (base + 2048) as u32;
            let tail = storage.as_mut_ptr().cast::<u8>().add(base).cast::<u16>();
            ptr::copy_nonoverlapping(logger.as_ptr(), tail, logger.len());
            ptr::copy_nonoverlapping(filename.as_ptr(), tail.add(1024), filename.len());
        }
        let mut handle = CONTROLTRACE_HANDLE::default();
        check(
            unsafe { StartTraceW(&mut handle, logger.as_ptr(), properties) },
            "StartTraceW (kernel profiler access or session contention)",
        )?;
        let mut session = Self {
            handle,
            properties: storage,
            path,
            closed: false,
            index,
            bindings: json!({"session":name,"scope":"system","etw_io":io}),
        };
        let event = CLASSIC_EVENT_ID {
            EventGuid: GUID::from_u128(0xce1dbfb4_137e_4da6_87b0_3f59aa102cbc),
            Type: 46,
            Reserved: [0; 7],
        };
        let code = unsafe {
            TraceSetInformation(
                handle,
                TraceStackTracingInfo,
                ptr::from_ref(&event).cast(),
                mem::size_of_val(&event) as u32,
            )
        };
        if code != ERROR_SUCCESS {
            session.stop()?;
            check(code, "TraceSetInformation (SampledProfile stacks)")?;
        }
        if let Some(group) = offer.get("pmc") {
            session.counters(group)?;
        }
        Ok(session)
    }

    fn counters(&mut self, group: &Value) -> Result<()> {
        let ids: Vec<u32> = serde_json::from_value(group["source_ids"].clone())?;
        ensure!((1..=64).contains(&ids.len()), "invalid PMC group");
        // Only this session's logger is configured. A failure drops the
        // owned session before any target can launch with a partial group.
        let switch = CLASSIC_EVENT_ID {
            EventGuid: GUID::from_u128(0x3d6fa8d1_fe05_11d0_9dda_00c04fd7ba7c),
            Type: 36,
            Reserved: [0; 7],
        };
        check(
            unsafe {
                TraceSetInformation(
                    self.handle,
                    TracePmcCounterListInfo,
                    ids.as_ptr().cast(),
                    mem::size_of_val(ids.as_slice()) as u32,
                )
            },
            &format!("TracePmcCounterListInfo {ids:?} (permissions or competing counters)"),
        )?;
        check(
            unsafe {
                TraceSetInformation(
                    self.handle,
                    TracePmcEventListInfo,
                    ptr::from_ref(&switch).cast(),
                    mem::size_of_val(&switch) as u32,
                )
            },
            "TracePmcEventListInfo (CSwitch)",
        )?;
        self.bindings["pmc"] = group.clone();
        self.bindings["pmc"]["armed_qpc"] = json!(qpc()?);
        Ok(())
    }

    pub fn bind(
        &mut self,
        root: Option<&Instance>,
        anchor: Option<(u64, u64)>,
        inputs: &Value,
        explicit: usize,
    ) {
        self.bindings["anchor"] = json!(anchor);
        let Some(root) = root else { return };
        self.bindings["root"] = json!({"pid":root.pid,"target":root.id()});
        let capture = || -> Result<Value> {
            let before = qpc()?;
            let modules = images::snapshot(root);
            let after = qpc()?;
            root.verify(&super::sample(root.pid)?.instance)?;
            Ok(match modules {
                Ok(modules) => {
                    json!({"start":before,"end":after,"images":modules.into_values().collect::<Vec<_>>()})
                }
                Err(e) => json!({"start":before,"end":after,"unavailable":e.to_string()}),
            })
        };
        self.bindings["snapshot"] =
            capture().unwrap_or_else(|e| json!({"unavailable":e.to_string()}));
        self.bindings["pdb_inputs"] = json!(
            inputs
                .as_array()
                .into_iter()
                .flatten()
                .take(explicit)
                .filter(|input| input["path"]
                    .as_str()
                    .is_some_and(|p| p.to_ascii_lowercase().ends_with(".pdb")))
                .collect::<Vec<_>>()
        );
    }

    fn read_pdbs(&mut self) {
        let mut available = 32u64 << 20;
        let mut inputs = Vec::new();
        for input in self.bindings["pdb_inputs"].as_array().into_iter().flatten() {
            let bytes = input["path"]
                .as_str()
                .filter(|_| {
                    input["bytes"]
                        .as_u64()
                        .is_some_and(|n| n > 0 && n <= available)
                })
                .and_then(|path| original(Path::new(path), available).ok())
                .filter(|(_, truncated)| !*truncated)
                .map(|(bytes, _)| {
                    available -= bytes.len() as u64;
                    STANDARD.encode(bytes)
                });
            inputs.push(bytes);
        }
        self.bindings["pdb_data"] = json!(inputs);
    }

    fn stop(&mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        let code = unsafe {
            ControlTraceW(
                self.handle,
                ptr::null(),
                self.properties.as_mut_ptr().cast(),
                EVENT_TRACE_CONTROL_STOP,
            )
        };
        // ERROR_MORE_DATA still stopped the session. Never reissue a stop for
        // a handle which may now belong to another controller.
        self.closed = matches!(code, ERROR_SUCCESS | ERROR_MORE_DATA);
        check(code, "stop owned ETW session")
    }

    pub fn close(mut self, sources: &mut [Source], now: u64, emit: &mut Emit) {
        let source = &mut sources[self.index];
        // This observer owns finalization, including a detach before process exit.
        source.enabled = false;
        if let Err(e) = self.stop() {
            source.reject(format!("{}: {e:#}", self.bindings["session"]));
            if !self.closed {
                return;
            }
            self.bindings["stop_metadata_unavailable"] = json!(true);
        }
        let p = unsafe { &*self.properties.as_ptr().cast::<EVENT_TRACE_PROPERTIES>() };
        self.bindings["events_lost"] = json!(p.EventsLost);
        self.bindings["buffers_lost"] = json!(p.LogBuffersLost);
        self.bindings["duration_ns"] = json!(now);
        if p.EventsLost > 0 || p.LogBuffersLost > 0 {
            source.reject("ETW session reported lost events or buffers");
        }
        if self.bindings["root"].is_null() {
            source.reject("root exited before ETW identity binding")
        }
        source.publish(json!({"kind":"windows.etw.session","name":"etw_stop","scope":"system","session":self.bindings["session"],
            "events_lost":p.EventsLost,"buffers_lost":p.LogBuffersLost,"buffers_written":p.BuffersWritten,
            "flags":p.EnableFlags,"clock":"QPC","buffer_size_kib":p.BufferSize}),now,emit);
        match original(&self.path, 64 << 20) {
            Ok((bytes, false)) if !bytes.is_empty() => {
                self.read_pdbs();
                source.publish(json!({"artifact":{"format":"windows-etl","base64":STANDARD.encode(bytes),"bindings":self.bindings}}),now,emit);
            }
            Ok(_) => source.reject("empty or oversized ETL"),
            Err(e) => source.reject(e),
        }
    }
}

impl Drop for Etw {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
