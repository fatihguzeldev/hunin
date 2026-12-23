// OS resources are read against a lifetime, never a remembered PID alone.
use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::*;
#[cfg(target_os = "macos")]
pub(crate) mod instruments;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::*;
#[cfg(any(windows, test))]
#[path = "windows/profiles.rs"]
pub(crate) mod profiles;
#[cfg(windows)]
mod windows;
#[cfg(all(test, not(windows)))]
#[path = "windows/sockets.rs"]
mod windows_sockets;
#[cfg(windows)]
pub(crate) use windows::*;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Instance {
    pub pid: u32,
    pub parent: u32,
    pub lifetime: String,
    pub image: String,
    pub image_id: Option<String>,
}
impl Instance {
    pub fn id(&self) -> String {
        format!("{}:{}:{}", std::env::consts::OS, self.pid, self.lifetime)
    }
    pub fn verify(&self, after: &Self) -> Result<()> {
        ensure!(
            self.pid == after.pid && self.lifetime == after.lifetime,
            "target instance changed"
        );
        Ok(())
    }
}
pub(crate) struct Sample {
    pub instance: Instance,
    pub user_ns: u64,
    pub kernel_ns: u64,
    pub resident: u64,
    pub native: Value,
}
impl Sample {
    pub fn rows(&self) -> [Value; 2] {
        let i = &self.instance;
        let mut cpu = json!({"kind":"metric","name":"cpu_time","unit":"ns","quantity":"cumulative","value":self.user_ns+self.kernel_ns,"target":i.id(),"pid":i.pid,"parent_pid":i.parent,"scope":"process","image":i.image,"image_id":i.image_id});
        let mut memory = cpu.clone();
        cpu["user_ns"] = json!(self.user_ns);
        cpu["kernel_ns"] = json!(self.kernel_ns);
        cpu["native"] = self.native.clone();
        cpu["units"] = native_units();
        cpu["units"]["user_ns"] = json!("ns");
        cpu["units"]["kernel_ns"] = json!("ns");
        memory["name"] = json!("resident_memory");
        memory["unit"] = json!("bytes");
        memory["quantity"] = json!("gauge");
        memory["value"] = json!(self.resident);
        memory["definition"] = json!(RESIDENT);
        #[cfg(target_os = "linux")]
        if let Some(tid) = self.native.get("address_space_tid") {
            memory["address_space_tid"] = tid.clone();
        }
        [cpu, memory]
    }
}

fn loaded_images(root: &Instance) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        let entries = images::executable_maps(root.pid)?;
        Ok(
            json!({"provider":"procfs executable mappings", "entries":entries,
            "scope":"native /proc/PID/maps lines. A name is not proof of runtime or build identity"}),
        )
    }
    #[cfg(target_os = "macos")]
    {
        vm::executable_regions(root.pid)
    }
    #[cfg(windows)]
    {
        listing(root)
    }
}

pub(crate) fn selected_target(pid: u32, lifetime: Option<&Value>) -> Result<Value> {
    let root = sample(pid)?.instance;
    ensure!(
        lifetime.is_none_or(|value| value == &root.lifetime),
        "selected process lifetime changed"
    );
    let modules = loaded_images(&root).unwrap_or_else(|e| json!({"unavailable":e.to_string()}));
    let after = sample(pid)?.instance;
    root.verify(&after)?;
    ensure!(
        root.image_id == after.image_id && root.image == after.image,
        "process image changed during discovery"
    );
    Ok(
        json!({"processes":[root], "modules":modules, "module_coverage":"snapshot only. changes during enumeration may be missed",
        "attach":{"mode":"attach","pid":pid,"lifetime":root.lifetime},
        "target":root.id()}),
    )
}

pub(crate) fn targets() -> Value {
    let mut visible = vec![];
    let mut inaccessible = 0;
    let ids = match parents(|| false) {
        Ok(ids) => ids,
        Err(e) => return json!({"error":e.to_string()}),
    };
    for (pid, _) in ids {
        match sample(pid) {
            Ok(s) => visible.push(s.instance),
            Err(_) => inaccessible += 1,
        }
    }
    json!({"processes":visible,"inaccessible_or_exited":inaccessible})
}

/// Python's time.monotonic_ns uses CLOCK_MONOTONIC on Linux, the Mach
/// absolute clock on macOS, and the performance counter on Windows.
#[cfg(unix)]
pub fn python_clock() -> Option<u64> {
    #[cfg(target_os = "macos")]
    let clock = libc::CLOCK_UPTIME_RAW;
    #[cfg(target_os = "linux")]
    let clock = libc::CLOCK_MONOTONIC;
    clock_ns(clock)
}

#[cfg(unix)]
pub fn clock_ns(clock: libc::clockid_t) -> Option<u64> {
    let mut value = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    (unsafe { libc::clock_gettime(clock, &mut value) } == 0)
        .then_some(value.tv_sec as u64 * 1_000_000_000 + value.tv_nsec as u64)
}
#[cfg(windows)]
pub fn python_clock() -> Option<u64> {
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    let (mut count, mut freq) = (0, 0);
    if unsafe { QueryPerformanceFrequency(&mut freq) } == 0
        || freq <= 0
        || unsafe { QueryPerformanceCounter(&mut count) } == 0
    {
        return None;
    }
    Some((count as u128 * 1_000_000_000 / freq as u128) as u64)
}

pub(crate) mod observer;

#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
pub(crate) mod walk;

pub(crate) mod counters;

pub fn thread_rows(instance: &Instance) -> Result<Vec<Value>> {
    instance.verify(&sample(instance.pid)?.instance)?;
    let mut rows = threads(instance.pid)?;
    instance.verify(&sample(instance.pid)?.instance)?;
    for row in &mut rows {
        if row["name"] == "thread_cpu_time" {
            row["units"]["user_ns"] = json!("ns");
            row["units"]["kernel_ns"] = json!("ns");
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    #[test]
    fn process_snapshot_preserves_accounting_and_native_units() {
        let sample = super::sample(std::process::id()).unwrap();
        let rows = sample.rows();
        let cpu = &rows[0];
        assert_eq!(cpu["units"]["kernel_ns"], "ns");
        assert_eq!(
            cpu["value"].as_u64().unwrap(),
            sample.user_ns + sample.kernel_ns
        );
        #[cfg(target_os = "macos")]
        assert!(cpu["native"]["qos_ticks"]["utility"].is_u64());
        #[cfg(target_os = "linux")]
        assert!(cpu["native"]["io_fields"]["write_bytes"].is_u64());
        #[cfg(windows)]
        assert!(cpu["native"]["io"]["ReadTransferCount"].is_u64());
    }
}

pub(crate) mod environment;

pub(crate) mod loopback;
