use super::{KERNEL_PROCESS, PERF_INFO, guid, modules::Modules, tdh, wide, win_error};
use crate::native::{Frame, Image, Language, Profile, Sample, etw};
use crate::process::{Error, ErrorKind, ProcessInstance, Result};
use std::{
    collections::BTreeMap,
    mem,
    path::Path,
    ptr,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::System::{Diagnostics::Etw::*, Performance::QueryPerformanceFrequency},
    core::GUID,
};

const PROCESS: GUID = GUID::from_u128(0x3d6fa8d0_fe05_11d0_9dda_00c04fd7ba7c);
const THREAD: GUID = GUID::from_u128(0x3d6fa8d1_fe05_11d0_9dda_00c04fd7ba7c);
const IMAGE: GUID = GUID::from_u128(0x2cb15d1d_5fc1_11d2_abe1_00a0c911f518);
const STACK_WALK: GUID = GUID::from_u128(0xdef2fe46_7bd6_4b80_bd94_f57fe20d0ce3);

fn equal(a: GUID, b: GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

struct Consumer {
    target: u32,
    frequency: u64,
    profile: Profile,
    stacks: etw::stacks::Index,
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
        if let Some(stack) = etw::target_stack_event(data, width, version, state.target)? {
            state.stacks.insert(stack, width);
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
        state.profile.samples.push(Sample {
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
            let events = state.profile.metadata["lifetime_events"]
                .as_array_mut()
                .unwrap();
            events.push(serde_json::json!({"provider":provider,"id":id,"opcode":opcode,"version":version,"timestamp":header.TimeStamp,"properties":properties}));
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

pub(super) fn extract(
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
                etw::images::launch(events, &manifest, &name, snapshot_qpc)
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
            if let Some((base, end)) = armed.and_then(|e| etw::images::range(&e["properties"])) {
                main.load_address = base;
                main.end_address = Some(end);
                consumer.profile.images.push(main);
                launch_load = events.iter().enumerate().find_map(|(index, event)| {
                    let time = event["timestamp"].as_u64()?;
                    if matching(&event)
                        && event["opcode"] == 10
                        && time > snapshot_qpc
                        && etw::images::range(&event["properties"]) == Some((base, end))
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
    let mut snapshot = etw::images::Snapshot::new(&consumer.profile.images, after);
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
            snapshot.change(time, etw::images::range(&event["properties"]));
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
            } else if etw::stacks::kernel_only(&addresses) {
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
