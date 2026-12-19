use super::{KERNEL_PROCESS, PERF_INFO, guid, modules::Modules, tdh, wide, win_error};
use crate::native::{Image, Language, Profile, Recording, Sample, Writer, etw};
use crate::process::{Error, ErrorKind, ProcessInstance, Result};
use std::{
    collections::BTreeMap,
    mem,
    path::Path,
    ptr,
    time::{Duration, Instant},
};
use windows_sys::{Win32::System::Diagnostics::Etw::*, core::GUID};

const PROCESS: GUID = GUID::from_u128(0x3d6fa8d0_fe05_11d0_9dda_00c04fd7ba7c);
const THREAD: GUID = GUID::from_u128(0x3d6fa8d1_fe05_11d0_9dda_00c04fd7ba7c);
const IMAGE: GUID = GUID::from_u128(0x2cb15d1d_5fc1_11d2_abe1_00a0c911f518);
const STACK_WALK: GUID = GUID::from_u128(0xdef2fe46_7bd6_4b80_bd94_f57fe20d0ce3);

fn equal(a: GUID, b: GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

struct Consumer<'a> {
    stop: Option<&'a std::sync::atomic::AtomicBool>,
    target: u32,
    profile: Profile,
    join: etw::spill::Join,
    writer: Writer,
    threads: BTreeMap<u32, u32>,
    error: Option<Error>,
    deadline: Instant,
    timeout: Duration,
}
unsafe extern "system" fn buffer_callback(log: *mut EVENT_TRACE_LOGFILEW) -> u32 {
    let consumer = unsafe { &mut *((*log).Context.cast::<Consumer>()) };
    if consumer.error.is_none() {
        consumer.error = crate::native::check_cancelled(consumer.stop).err();
    }
    if consumer.deadline <= Instant::now() || consumer.error.is_some() {
        if consumer.error.is_none() {
            consumer.error = Some(Error::new(
                ErrorKind::Timeout,
                "etl extraction deadline exceeded",
            ));
        }
        0
    } else {
        consumer.deadline = Instant::now() + consumer.timeout;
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
    if equal(header.ProviderId, STACK_WALK) && opcode == 32 {
        if let Some(stack) = etw::target_stack_event(data, width, version, state.target)? {
            state.join.insert(&stack, width)?;
        }
        return Ok(());
    }
    if equal(header.ProviderId, PERF_INFO) && opcode == 46 {
        let sample = etw::profile_event(data, width, version)?;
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
        state.join.sample(&Sample {
            instruction_pointer: sample.instruction_pointer,
            producer_fields: serde_json::json!({"provider":guid(header.ProviderId),"opcode":opcode,"version":version,"pointer_width":width,"unused_count":sample.count}),
            process_id: pid,
            timestamp,
            thread_id: sample.thread_id as u64,
            cpu: None,
            weight: 1,
            weight_unit: "sample".into(),
            frames: Vec::new(),
        })?;
        return Ok(());
    }
    let thread = equal(header.ProviderId, THREAD);
    let image = equal(header.ProviderId, IMAGE);
    let id = header.EventDescriptor.Id;
    let manifest_image = equal(header.ProviderId, KERNEL_PROCESS) && matches!(id, 5 | 6);
    if thread || image || manifest_image || equal(header.ProviderId, PROCESS) {
        // kernel events can run in another process context. ask tdh for payload
        // ownership before decoding every field of a machine-wide rundown.
        let pid_name = if manifest_image {
            windows_sys::core::w!("ProcessID")
        } else {
            windows_sys::core::w!("ProcessId")
        };
        if let Some(pid) = tdh::u32(event, pid_name)
            && pid != state.target
        {
            if !thread {
                return Ok(());
            }
            if let Some(tid) = tdh::u32(event, windows_sys::core::w!("TThreadId")) {
                state.threads.remove(&tid);
                return Ok(());
            }
        }
        let provider = guid(header.ProviderId);
        let properties = tdh::fields(event)?;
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
            state.writer.event(serde_json::json!({"provider":provider,"id":id,"opcode":opcode,"version":version,"timestamp":header.TimeStamp,"properties":properties}))?;
        }
    }
    Ok(())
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
    if std::fs::metadata(path)?.len() > 256 * 1024 * 1024 {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "in-memory etl import exceeds 256 mib",
        ));
    }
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
        None,
    )?
    .into_profile()
}

pub(super) fn extract(
    path: &Path,
    target: &ProcessInstance,
    language: Language,
    modules: Modules,
    timeout: Duration,
    loss: bool,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Recording> {
    let Modules {
        images,
        after: snapshot_qpc,
        pending,
        suspended,
    } = modules;
    let area = path
        .parent()
        .ok_or_else(|| Error::invalid("missing etl parent"))?;
    let mut name = wide(path.as_os_str());
    let mut log: EVENT_TRACE_LOGFILEW = unsafe { mem::zeroed() };
    log.LogFileName = name.as_mut_ptr();
    log.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
    log.Anonymous2.EventRecordCallback = Some(event_callback);
    log.BufferCallback = Some(buffer_callback);
    let mut profile = etw::profile::new(path, language, images, super::qpc_frequency()?);
    profile.metadata["lifetime_events"] = serde_json::json!([]);
    profile.metadata["sample_count_field"] = "documented unused payload field is retained in producer_fields.unused_count; weight is one sample, not cpu duration".into();
    let mut consumer = Consumer {
        stop,
        target: target.pid,
        profile,
        writer: Writer::new(area),
        join: etw::spill::Join::new(area)?,
        threads: BTreeMap::new(),
        error: None,
        deadline: Instant::now() + timeout,
        timeout,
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
    let frequency = log.LogfileHeader.PerfFreq as u64;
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
    consumer.profile.metadata["qpc_frequency"] = frequency.into();
    consumer.profile.ticks_per_second = frequency;
    let header = &consumer.profile.metadata["etl_header"];
    let loss = loss
        || header["finalized"] != true
        || header["events_lost"] != 0
        || header["buffers_lost"] != 0;
    let process = guid(PROCESS);
    let image = guid(IMAGE);
    let manifest = guid(KERNEL_PROCESS);
    let mut launch_load = None;
    let mut after = snapshot_qpc;
    if let Some((name, mut main)) = pending {
        if suspended {
            let mut first = None;
            consumer.writer.events(|index, event| {
                crate::native::check_cancelled(stop)?;
                if first.is_none() && event["provider"] == manifest && event["id"] == 5 {
                    first = Some(
                        etw::images::launch(
                            std::slice::from_ref(event),
                            &manifest,
                            &name,
                            snapshot_qpc,
                        )
                        .map(|(_, t, b, e)| (index, t, b, e)),
                    );
                }
                Ok(())
            })?;
            if let Some((index, time, base, end)) = first.flatten() {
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
            // DCStart identifies what was mapped at arm time. windows reports
            // the same range as a load when the primary thread starts running.
            let matching = |event: &serde_json::Value| {
                event["provider"] == image && event["properties"]["FileName"] == name
            };
            let mut armed = None;
            consumer.writer.events(|_, event| {
                if armed.is_none()
                    && matching(event)
                    && event["opcode"] == 3
                    && event["timestamp"]
                        .as_u64()
                        .is_some_and(|t| t <= snapshot_qpc)
                {
                    armed = Some(etw::images::range(&event["properties"]));
                }
                Ok(())
            })?;
            if let Some((base, end)) = armed.flatten() {
                main.load_address = base;
                main.end_address = Some(end);
                consumer.profile.images.push(main);
                consumer.writer.events(|index, event| {
                    crate::native::check_cancelled(stop)?;
                    if launch_load.is_none()
                        && let Some(time) = event["timestamp"].as_u64()
                        && matching(event)
                        && event["opcode"] == 10
                        && time > snapshot_qpc
                        && etw::images::range(&event["properties"]) == Some((base, end))
                    {
                        after = time;
                        launch_load = Some(index);
                    }
                    Ok(())
                })?;
            } else {
                consumer
                    .profile
                    .issues
                    .push("no matching main image in etw startup rundown".into());
            }
        }
    }
    let mut snapshot = etw::images::Snapshot::new(&consumer.profile.images, after);
    consumer.writer.events(|index, event| {
        crate::native::check_cancelled(stop)?;
        if launch_load == Some(index) {
            return Ok(());
        }
        let time = event["timestamp"]
            .as_u64()
            .ok_or_else(|| Error::invalid("invalid lifetime qpc"))?;
        let opcode = event["opcode"].as_u64();
        if (event["provider"] == image && matches!(opcode, Some(2 | 10)))
            || (event["provider"] == manifest && matches!(event["id"].as_u64(), Some(5 | 6)))
        {
            snapshot.change(time, etw::images::range(&event["properties"]));
        }
        if event["provider"] == process && matches!(opcode, Some(1 | 2)) {
            snapshot.process_end = snapshot.process_end.min(time);
        }
        Ok(())
    })?;
    if suspended {
        consumer.profile.metadata["image_provider"] = "Microsoft-Windows-Kernel-Process".into();
    }
    consumer.profile.metadata["module_snapshot_qpc"] = snapshot_qpc.into();
    consumer.profile.metadata["image_bindings_after_qpc"] = after.into();
    etw::profile::finish(
        consumer.profile,
        consumer.join,
        snapshot,
        loss,
        consumer.writer,
        stop,
    )
}

#[cfg(test)]
mod header_tests {
    use super::*;
    #[test]
    fn raw_clock_loss_and_finalization_remain_interpretable() {
        let mut profile = etw::profile::new(Path::new("test.etl"), Language::C, Vec::new(), 1);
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
