//! The host and processor flavors describe overlapping populations. Keep
//! the native 32-bit ticks, even when a host total has already wrapped.
use super::*;

fn ticks(data: &[u32]) -> Value {
    json!({"user":data[libc::CPU_STATE_USER as usize],
        "system":data[libc::CPU_STATE_SYSTEM as usize],
        "idle":data[libc::CPU_STATE_IDLE as usize],
        "nice":data[libc::CPU_STATE_NICE as usize]})
}

fn aggregate(port: libc::host_t) -> Result<Value> {
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    let mut value: libc::host_cpu_load_info = unsafe { mem::zeroed() };
    let rc = unsafe {
        libc::host_statistics(
            port,
            libc::HOST_CPU_LOAD_INFO,
            std::ptr::from_mut(&mut value).cast(),
            &mut count,
        )
    };
    ensure!(
        rc == 0 && count == libc::HOST_CPU_LOAD_INFO_COUNT,
        "Mach CPU accounting unavailable ({rc}, {count} words)"
    );
    Ok(ticks(&value.cpu_ticks))
}

#[allow(deprecated)]
fn processors(port: libc::host_t) -> Result<Value> {
    let (mut count, mut words) = (0, 0);
    let mut base = std::ptr::null_mut();
    let rc = unsafe {
        libc::host_processor_info(
            port,
            libc::PROCESSOR_CPU_LOAD_INFO,
            &mut count,
            &mut base,
            &mut words,
        )
    };
    ensure!(
        rc == 0 && !base.is_null(),
        "Mach processor accounting unavailable ({rc})"
    );
    // Mach returns an out-of-line allocation owned by our task.
    // Validate its shape before making a slice and release on mismatch too.
    let valid = (1..=4096).contains(&count) && words == count * libc::CPU_STATE_MAX as u32;
    let mut cpus = json!({});
    if valid {
        let data = unsafe { std::slice::from_raw_parts(base.cast::<u32>(), words as usize) };
        for (index, slice) in data.chunks_exact(libc::CPU_STATE_MAX as usize).enumerate() {
            cpus[format!("cpu{index}")] = ticks(slice);
        }
    }
    let released = unsafe {
        libc::vm_deallocate(
            libc::mach_task_self(),
            base as usize,
            words as usize * mem::size_of::<libc::integer_t>(),
        )
    };
    ensure!(
        released == 0,
        "failed to release Mach processor data ({released})"
    );
    ensure!(
        valid,
        "invalid processor count or record size ({count}, {words} words)"
    );
    Ok(cpus)
}

pub(crate) fn rows(root: &Instance) -> Result<Vec<Value>> {
    root.verify(&sample(root.pid)?.instance)?;
    let (total, cpus) = with_host(|port| Ok((aggregate(port)?, processors(port))))?;
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    ensure!(hz > 0, "CPU clock scale unavailable");
    let units = json!({"user":"ticks","system":"ticks","nice":"ticks","idle":"ticks"});
    let mut row = json!({"kind":"event","name":"host_cpu","scope":"system",
        "host_id":format!("macos:boot:{}",boot()?),"provider":"HOST_CPU_LOAD_INFO and PROCESSOR_CPU_LOAD_INFO",
        "ticks":total,"units":{"ticks":units},"ticks_per_second":hz,
        "quantity":"cumulative","counter_width":32,"wraps":"unknown",
        "meaning":"overlapping host and processor counts in adjacent snapshots. other tasks included. processor index gives no core class or task placement",
        "unavailable":"actual operating frequency, process affinity and CPU quota are not supplied by these interfaces"});
    match cpus {
        Ok(data) => {
            for name in data.as_object().unwrap().keys() {
                row["units"]["processors"][name] = units.clone();
            }
            row["processors"] = data;
        }
        Err(e) => row["processors_unavailable"] = json!(e.to_string()),
    }
    for (field, name) in [
        ("logical_processors_online", c"hw.activecpu"),
        ("physical_processors", c"hw.physicalcpu"),
        ("logical_processors_max", c"hw.logicalcpu_max"),
    ] {
        if let Ok(n) = unsafe { sysctl::<u32>(name) } {
            row[field] = json!(n);
        }
    }
    for (field, name) in [
        ("nominal_hz", c"hw.cpufrequency"),
        ("minimum_hz", c"hw.cpufrequency_min"),
        ("maximum_hz", c"hw.cpufrequency_max"),
    ] {
        if let Ok(hz) = unsafe { sysctl::<u64>(name) } {
            row["frequency"][field] = json!(hz);
            row["units"]["frequency"][field] = json!("Hz");
        }
    }
    let power = power(&row["host_id"]);
    root.verify(&sample(root.pid)?.instance)?;
    Ok(vec![row, power])
}

fn power(host: &Value) -> Value {
    unsafe extern "C" {
        fn hunin_power(state: *mut i64, low_power: *mut i64);
    }
    let (mut state, mut low) = (-1, -1);
    // NSProcessInfo reports system state. The older IOKit warning query
    // can block an entire sampling interval and is deliberately excluded.
    unsafe { hunin_power(&mut state, &mut low) };
    json!({"kind":"event","name":"host_power","scope":"system","host_id":host,
        "quantity":"gauge","provider":"NSProcessInfo",
        "thermal_state_raw":state,"thermal_state":match state {
            0=>"nominal",1=>"fair",2=>"serious",3=>"critical",_=>"unknown"
        },
        "low_power_mode":matches!(low,0|1).then_some(low==1),
        "meaning":"system policy and thermal state only. no per-task attribution, measured frequency or throttle duration"})
}
