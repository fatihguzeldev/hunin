// A job-less handle to QueryInformationJobObject names the observer's
// immediate job. Apply that job's limits only after finding the selected
// lifetime in its process list. Never return the other member identities.
use super::*;
use std::ptr;
use windows_sys::Win32::System::{
    JobObjects::*,
    Memory::{
        GetProcessWorkingSetSizeEx, QUOTA_LIMITS_HARDWS_MAX_ENABLE, QUOTA_LIMITS_HARDWS_MIN_ENABLE,
    },
    Power::{CallNtPowerInformation, PROCESSOR_POWER_INFORMATION, ProcessorInformation},
    Threading::{
        GetActiveProcessorGroupCount, GetPriorityClass, GetProcessInformation,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling,
    },
};

fn observer_job_contains(pid: u32) -> std::io::Result<bool> {
    let mut list = vec![0usize; 4098];
    let mut used = 0;
    if unsafe {
        QueryInformationJobObject(
            ptr::null_mut(),
            JobObjectBasicProcessIdList,
            list.as_mut_ptr().cast(),
            mem::size_of_val(&list[..]) as u32,
            &mut used,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let offset =
        mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList) / mem::size_of::<usize>();
    let count = unsafe {
        (*list.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>()).NumberOfProcessIdsInList
    } as usize;
    let ids = list
        .get(offset..)
        .and_then(|s| s.get(..count))
        .ok_or_else(|| std::io::Error::other("invalid job member count"))?;
    Ok(ids.contains(&(pid as usize)))
}

fn cpu_limit() -> Value {
    let mut rate = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
    if unsafe {
        QueryInformationJobObject(
            ptr::null_mut(),
            JobObjectCpuRateControlInformation,
            ptr::from_mut(&mut rate).cast(),
            mem::size_of_val(&rate) as u32,
            ptr::null_mut(),
        )
    } == 0
    {
        return unavailable();
    }
    let flags = rate.ControlFlags;
    let enabled = flags & JOB_OBJECT_CPU_RATE_CONTROL_ENABLE != 0;
    let mut value = json!({"flags":flags,"enabled":enabled,"hard_cap":flags & JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP!=0});
    if enabled {
        if flags & JOB_OBJECT_CPU_RATE_CONTROL_WEIGHT_BASED != 0 {
            value["relative_weight"] = json!(unsafe { rate.Anonymous.Weight });
        } else if flags & JOB_OBJECT_CPU_RATE_CONTROL_MIN_MAX_RATE != 0 {
            let range = unsafe { rate.Anonymous.Anonymous };
            value["min_per_10000"] = json!(range.MinRate);
            value["max_per_10000"] = json!(range.MaxRate);
        } else {
            value["rate_per_10000"] = json!(unsafe { rate.Anonymous.CpuRate });
        }
    }
    value
}

fn extended() -> Value {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    if unsafe {
        QueryInformationJobObject(
            ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            ptr::from_mut(&mut limits).cast(),
            mem::size_of_val(&limits) as u32,
            ptr::null_mut(),
        )
    } == 0
    {
        return unavailable();
    }
    let basic = limits.BasicLimitInformation;
    let enabled = |flag| basic.LimitFlags & flag != 0;
    json!({"flags":basic.LimitFlags,
        "job_memory_bytes":enabled(JOB_OBJECT_LIMIT_JOB_MEMORY).then_some(limits.JobMemoryLimit),
        "process_memory_bytes":enabled(JOB_OBJECT_LIMIT_PROCESS_MEMORY).then_some(limits.ProcessMemoryLimit),
        "max_working_set_bytes":enabled(JOB_OBJECT_LIMIT_WORKINGSET).then_some(basic.MaximumWorkingSetSize),
        "min_working_set_bytes":enabled(JOB_OBJECT_LIMIT_WORKINGSET).then_some(basic.MinimumWorkingSetSize),
        "job_user_time_100ns":enabled(JOB_OBJECT_LIMIT_JOB_TIME).then_some(basic.PerJobUserTimeLimit),
        "process_user_time_100ns":enabled(JOB_OBJECT_LIMIT_PROCESS_TIME).then_some(basic.PerProcessUserTimeLimit),
        "affinity_mask":enabled(JOB_OBJECT_LIMIT_AFFINITY).then_some(basic.Affinity),
        "active_processes":enabled(JOB_OBJECT_LIMIT_ACTIVE_PROCESS).then_some(basic.ActiveProcessLimit)})
}

pub(super) fn job(pid: u32, handle: HANDLE) -> Value {
    let mut member = 0;
    if unsafe { IsProcessInJob(handle, ptr::null_mut(), &mut member) } == 0 {
        return unavailable();
    }
    let mut info = json!({"member":member!=0,"scope":"any job","identity":null,"cpu_quota":null});
    if member != 0 {
        info["shared_limits"] = match observer_job_contains(pid) {
            Ok(true) => {
                json!({"scope":"observer immediate job containing target","other_nested_limits":"unknown",
                "cpu":cpu_limit(),"limits":extended()})
            }
            Ok(false) => json!({"unavailable":"no handle for target job"}),
            Err(e) => json!({"unavailable":e.to_string()}),
        };
    }
    info
}

pub(super) fn process(handle: HANDLE) -> Value {
    let (mut low, mut high, mut flags) = (0, 0, 0);
    let working = if unsafe { GetProcessWorkingSetSizeEx(handle, &mut low, &mut high, &mut flags) }
        == 0
    {
        unavailable()
    } else {
        json!({"min_bytes":low,"max_bytes":high,"flags":flags,
            "hard_max":flags&QUOTA_LIMITS_HARDWS_MAX_ENABLE!=0,"hard_min":flags&QUOTA_LIMITS_HARDWS_MIN_ENABLE!=0})
    };
    let mut state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ..Default::default()
    };
    let power = if unsafe {
        GetProcessInformation(
            handle,
            ProcessPowerThrottling,
            ptr::from_mut(&mut state).cast(),
            mem::size_of_val(&state) as u32,
        )
    } == 0
    {
        unavailable()
    } else {
        json!({"control_mask":state.ControlMask,"state_mask":state.StateMask})
    };
    let priority = unsafe { GetPriorityClass(handle) };
    json!({"working_set":working,"power_throttling":power,"priority_class":(priority!=0).then_some(priority)})
}

pub(crate) fn frequency() -> Value {
    let count = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) } as usize;
    if !(1..=64).contains(&count) || unsafe { GetActiveProcessorGroupCount() } != 1 {
        return json!({"unavailable":"requires one identifiable processor group"});
    }
    let mut data = vec![PROCESSOR_POWER_INFORMATION::default(); count];
    let status = unsafe {
        CallNtPowerInformation(
            ProcessorInformation,
            ptr::null(),
            0,
            data.as_mut_ptr().cast(),
            mem::size_of_val(&data[..]) as u32,
        )
    };
    if status != 0 {
        return json!({"unavailable":{"ntstatus":status}});
    }
    let processors = data
        .into_iter()
        .map(|p| {
            json!({"number":p.Number,"current":p.CurrentMhz,"maximum":p.MaxMhz,
        "limit":p.MhzLimit,"idle_state":p.CurrentIdleState})
        })
        .collect::<Vec<_>>();
    json!({"provider":"CallNtPowerInformation","unit":"MHz","scope":"system logical processors",
        "meaning":"reported power state at read time, no attribution to a task","processors":processors})
}

pub(crate) fn power() -> Value {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut status) } == 0 {
        return unavailable();
    }
    json!({"provider":"GetSystemPowerStatus","scope":"system",
        "ac_line_status":status.ACLineStatus,"system_status_flag":status.SystemStatusFlag,
        "ac_online":(status.ACLineStatus<=1).then_some(status.ACLineStatus==1),
        "meaning":"SystemStatusFlag reports battery saver on Windows 10 and later. power policy does not measure throttling."})
}
