use super::{events::Header, trace::project};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    io,
    os::windows::ffi::OsStrExt,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Diagnostics::Etw::*;

struct Consumer {
    pointer_size: usize,
    rows: Vec<Value>,
    error: Option<String>,
    skipped: u64,
    malformed: u64,
    malformed_io: u64,
    first_issue: Option<String>,
    deadline: Instant,
    budget: usize,
}

impl Consumer {
    fn read(&mut self, event: &EVENT_RECORD) -> Result<()> {
        let h = &event.EventHeader;
        let g = h.ProviderId;
        let provider = uuid::Uuid::from_fields(g.data1, g.data2, g.data3, &g.data4);
        let cpu = unsafe {
            if h.Flags & EVENT_HEADER_FLAG_PROCESSOR_INDEX as u16 != 0 {
                event.BufferContext.Anonymous.ProcessorIndex
            } else {
                event.BufferContext.Anonymous.Anonymous.ProcessorNumber as u16
            }
        };
        let header = Header {
            provider: provider.as_u128(),
            opcode: h.EventDescriptor.Opcode,
            version: h.EventDescriptor.Version,
            width: match u32::from(h.Flags)
                & (EVENT_HEADER_FLAG_32_BIT_HEADER | EVENT_HEADER_FLAG_64_BIT_HEADER)
            {
                EVENT_HEADER_FLAG_32_BIT_HEADER => 4,
                EVENT_HEADER_FLAG_64_BIT_HEADER => 8,
                0 => self.pointer_size,
                _ => 0,
            },
            ticks: u64::try_from(h.TimeStamp).context("negative ETW QPC")?,
            pid: h.ProcessId,
            tid: h.ThreadId,
            cpu,
        };
        let data = if event.UserDataLength == 0 {
            &[][..]
        } else {
            ensure!(!event.UserData.is_null(), "missing event payload");
            unsafe {
                std::slice::from_raw_parts(
                    event.UserData.cast::<u8>(),
                    event.UserDataLength as usize,
                )
            }
        };
        match header.decode(data) {
            Ok(Some(mut row)) => {
                if row["kind"] == "windows.etw.switch" {
                    match super::pmc::extension(event) {
                        Ok(Some(values)) => row["pmc_counts"] = values,
                        Ok(None) => (),
                        Err(e) => row["pmc_error"] = json!(e.to_string()),
                    }
                }
                row["event_number"] = json!(
                    self.skipped + self.malformed + self.malformed_io + self.rows.len() as u64
                );
                self.budget = self
                    .budget
                    .checked_sub(serde_json::to_vec(&row)?.len())
                    .context("ETL projection exceeds limit")?;
                ensure!(self.rows.len() < 175_000, "ETL event limit");
                self.rows.push(row);
            }
            Ok(None) => self.skipped += 1,
            Err(e) => {
                use super::io::{DISK, FILE, TCP, UDP};
                if matches!(header.provider, DISK | FILE | TCP | UDP) {
                    self.malformed_io += 1;
                } else {
                    self.malformed += 1;
                }
                self.first_issue.get_or_insert_with(|| e.to_string());
            }
        }
        Ok(())
    }
}

unsafe extern "system" fn event_callback(raw: *mut EVENT_RECORD) {
    let event = unsafe { &*raw };
    let consumer = unsafe { &mut *event.UserContext.cast::<Consumer>() };
    if consumer.error.is_some() {
        return;
    }
    match catch_unwind(AssertUnwindSafe(|| consumer.read(event))) {
        Ok(Ok(())) => (),
        Ok(Err(e)) => consumer.error = Some(e.to_string()),
        Err(_) => consumer.error = Some("ETL decoder panicked".into()),
    }
}

unsafe extern "system" fn next_buffer(log: *mut EVENT_TRACE_LOGFILEW) -> u32 {
    let c = unsafe { &mut *(*log).Context.cast::<Consumer>() };
    if Instant::now() > c.deadline {
        c.error.get_or_insert_with(|| "ETL read timeout".into());
    }
    c.error.is_none() as u32
}

/// Decode only the supplied bytes, never a path carried in an event.
pub fn etl(bytes: &[u8], bindings: Option<&Value>) -> Result<Vec<Value>> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= 32 << 20,
        "invalid ETL length"
    );
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("recording.etl");
    std::fs::write(&path, bytes)?;
    let mut name: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut consumer = Consumer {
        pointer_size: 0,
        rows: vec![],
        error: None,
        skipped: 0,
        malformed: 0,
        malformed_io: 0,
        first_issue: None,
        deadline: Instant::now() + Duration::from_secs(30),
        budget: 64 << 20,
    };
    let mut log = EVENT_TRACE_LOGFILEW {
        LogFileName: name.as_mut_ptr(),
        Context: ptr::from_mut(&mut consumer).cast(),
        BufferCallback: Some(next_buffer),
        ..Default::default()
    };
    log.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
    log.Anonymous2.EventRecordCallback = Some(event_callback);
    let handle = unsafe { OpenTraceW(&mut log) };
    if handle.Value == u64::MAX {
        return Err(io::Error::last_os_error()).context("OpenTraceW");
    }
    let header = log.LogfileHeader;
    let detail = unsafe { header.Anonymous2.Anonymous };
    consumer.pointer_size = detail.PointerSize as usize;
    let valid = header.ReservedFlags == 1
        && header.PerfFreq > 0
        && detail.PointerSize as usize == std::mem::size_of::<usize>();
    let status = if valid {
        unsafe { ProcessTrace(&handle, 1, ptr::null(), ptr::null()) }
    } else {
        0
    };
    unsafe {
        CloseTrace(handle);
    }
    ensure!(valid, "ETL requires QPC and matching pointer layout");
    if status != 0 && consumer.error.is_none() {
        consumer.error = Some(format!(
            "ProcessTrace: {}",
            io::Error::from_raw_os_error(status as i32)
        ));
    }
    use sha2::{Digest, Sha256};
    let report = json!({"kind":"windows.etw.report","name":"ETL","scope":"system","clock":"QPC",
        "trace_id":format!("{:x}",Sha256::digest(bytes)),
        "qpc_frequency":header.PerfFreq,"start_filetime":header.StartTime,"end_filetime":header.EndTime,
        "pointer_size":detail.PointerSize,"events_lost":detail.EventsLost,"buffers_lost":header.BuffersLost,
        "finalized":header.EndTime!=0,"malformed":consumer.malformed,"malformed_io":consumer.malformed_io,"first_issue":consumer.first_issue,
        "unprojected_events":consumer.skipped,"read_error":consumer.error,"logical_processors":header.NumberOfProcessors});
    project(consumer.rows, report, bindings.unwrap_or(&Value::Null))
}
