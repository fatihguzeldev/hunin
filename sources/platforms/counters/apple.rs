// The processor's event dictionary, process accounting and Instruments
// samples are separate interfaces. A dictionary entry cannot arm a counter.
use super::*;
use anyhow::Context;
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString},
    fs, io,
    process::Command,
};

fn sysctl(name: &CStr) -> Result<Vec<u8>> {
    let mut data = [0_u8; 256];
    let mut len = data.len();
    // sysctlbyname bounds the copied value by len. No write request.
    if unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            data.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(data[..len].to_vec())
}
fn integer(name: &CStr) -> Result<u32> {
    Ok(u32::from_ne_bytes(
        sysctl(name)?
            .try_into()
            .ok()
            .context("expected a 32-bit processor identifier")?,
    ))
}

fn definitions() -> Result<Value> {
    let cpu = integer(c"hw.cputype")?;
    let subtype = integer(c"hw.cpusubtype")?;
    let family = integer(c"hw.cpufamily")?;
    let path = format!("/usr/share/kpep/cpu_{cpu:x}_{subtype:x}_{family:x}.plist");
    let file = fs::canonicalize(&path)
        .with_context(|| format!("no matching KPEP definition for {path}"))?;
    let meta = file.metadata()?;
    ensure!(
        file.starts_with("/usr/share/kpep") && meta.is_file() && meta.len() <= 2 << 20,
        "invalid KPEP definition file"
    );
    let bytes = fs::read(&file)?;
    let output = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-", "--"])
        .arg(&file)
        .output()?;
    ensure!(
        output.status.success() && fs::read(&file)? == bytes,
        "KPEP definition unreadable or changed"
    );
    let raw: Value = serde_json::from_slice(&output.stdout)?;
    let count = raw["system"]["cpu"]["events"]
        .as_object()
        .map(|events| events.len());
    Ok(
        json!({"provider":"KPEP","file":file,"sha256":format!("{:x}",Sha256::digest(bytes)),
        "cputype":cpu,"cpusubtype":subtype,"cpufamily":family,"cpu_event_count":count,
        "access":"definitions only. no direct programmable PMU access probed or configured",
        "native":raw}),
    )
}

pub(crate) fn events() -> Value {
    json!([
        {"name":"cycles","native":"ri_cycles","core_type":"all","versions":[4,6]},
        {"name":"instructions","native":"ri_instructions","core_type":"all","versions":[4,6]},
        {"name":"pcycles","native":"ri_pcycles","core_type":"performance","versions":[6]},
        {"name":"pinstructions","native":"ri_pinstructions","core_type":"performance","versions":[6]}
    ])
}

pub(crate) fn inventory() -> Value {
    let levels = integer(c"hw.nperflevels").ok();
    let mut classes = vec![];
    for i in 0..levels.unwrap_or(0).min(32) {
        let key = |field| CString::new(format!("hw.perflevel{i}.{field}")).unwrap();
        let name = sysctl(&key("name"))
            .ok()
            .and_then(|data| CString::from_vec_with_nul(data).ok())
            .and_then(|s| s.into_string().ok());
        classes.push(json!({"level":i,"name":name,
            "logical_cpus":integer(&key("logicalcpu")).ok(),"physical_cpus":integer(&key("physicalcpu")).ok()}));
    }
    json!({"provider":"proc_pid_rusage","scope":"process","mode":"counting",
        "events":events(),"core_types":classes,"number_of_levels":levels,
        "access":"checked on the bound process. older kernels may supply only totals",
        "grouping":"one process accounting read, fixed fields. no selectable masks or privilege filter",
        "sampled":{"source":"macos.instruments","instruments":"counters","access":"untested until recording",
            "scope":"CPU Counters template. inspect the retained table definitions and sample core ids"},
        "processor_definitions":definitions().unwrap_or_else(|e|json!({"error":e.to_string()}))})
}

unsafe extern "C" {
    fn hunin_rusage_v6(pid: i32, fields: *mut u64) -> i32;
}

pub(super) fn rows(before: &Sample) -> Vec<Value> {
    let mut raw = [0_u64; 4];
    // The C helper fills the four fields from one SDK-sized RUSAGE_INFO_V6.
    let errno = unsafe { hunin_rusage_v6(before.instance.pid as i32, raw.as_mut_ptr()) };
    let (provider, len) = if errno == 0 {
        ("proc_pid_rusage.v6", 4)
    } else {
        raw[0] = before.native["cycles_raw"].as_u64().unwrap_or(0);
        raw[1] = before.native["instructions_raw"].as_u64().unwrap_or(0);
        ("proc_pid_rusage.v4", 2)
    };
    let mut rows = vec![];
    for (index, event) in events().as_array().unwrap().iter().take(len).enumerate() {
        let count = raw[index];
        let mut row = json!({"kind":"metric","name":event["name"],"native_field":event["native"],
            "quantity":"cumulative","unit":"count","scope":"process","core_type":event["core_type"],
            "provider":provider,"raw_count":count,"mode":"counting","scaled":false,"reported_width":64,
            "window":"process lifetime","counter_width":"unknown","overflow":"unknown","reset_reporting":"unavailable",
            "privilege_filter":"unknown","multiplexing":"unknown","enabled_ns":null,"running_ns":null,
            "group":"same process accounting read","sample_period":null});
        if errno != 0 {
            row["v6_unavailable_errno"] = json!(errno);
        }
        if count > 0 {
            row["value"] = json!(count);
            // Put paired inputs on one row only, without merging core types.
            if index % 2 == 0 && raw[index + 1] > 0 {
                row["paired_instructions"] = json!(raw[index + 1]);
                row["units"] = json!({"paired_instructions":"count"});
            }
        } else {
            row["event"] = event["name"].clone();
            row["name"] = json!(if index < 2 {
                "counter_unavailable"
            } else {
                "counter_unconfirmed"
            });
            row["kind"] = json!("event");
            row["reason"] = json!("zero cannot establish counter availability or absence of work");
        }
        rows.push(row);
    }
    rows
}
