use super::*;
#[cfg(target_os = "linux")]
use std::{fs::File, io::Read, os::fd::FromRawFd};

#[derive(Default)]
pub(crate) struct Counters {
    #[cfg(target_os = "linux")]
    events: Vec<(&'static str, File)>,
}
impl Counters {
    pub fn read(&mut self, instance: &Instance) -> Result<Vec<Value>> {
        let before = sample(instance.pid)?;
        instance.verify(&before.instance)?;
        let mut rows = vec![];
        #[cfg(target_os = "macos")]
        {
            for name in ["cycles", "instructions"] {
                let value = &before.native[format!("{name}_raw")];
                ensure!(
                    value.as_u64().is_some_and(|n| n > 0),
                    "rusage hardware counter unavailable or unconfirmed zero"
                );
                rows.push(json!({"kind":"metric","name":name,"value":value,"quantity":"cumulative","unit":"count","scope":"process","provider":"proc_pid_rusage.v4","multiplexing":"unknown","privilege_filter":"unknown","counter_width":"unknown"}))
            }
        }
        #[cfg(windows)]
        {
            rows.push(json!({"kind":"metric","name":"cycles","value":super::cycles(instance.pid)?,"quantity":"cumulative","unit":"count","provider":"QueryProcessCycleTime","frequency":super::frequency(),"scope":"process"}));
        }
        #[cfg(target_os = "linux")]
        {
            if self.events.is_empty() {
                // perf_event_attr v0, PERF_TYPE_HARDWARE, user only. Ask the
                // kernel for both enabled and running time for every event.
                let mut events = vec![];
                for (selector, name) in [
                    "cycles",
                    "instructions",
                    "cache_references",
                    "cache_misses",
                    "branches",
                    "branch_misses",
                ]
                .into_iter()
                .enumerate()
                {
                    let mut attr = [0u64; 8];
                    attr[0] = 64u64 << 32;
                    attr[1] = selector as u64;
                    attr[4] = 3;
                    attr[5] = (1 << 5) | (1 << 6);
                    let fd = unsafe {
                        libc::syscall(
                            libc::SYS_perf_event_open,
                            attr.as_ptr(),
                            instance.pid as i32,
                            -1,
                            -1,
                            8,
                        )
                    };
                    if fd < 0 {
                        return Err(std::io::Error::last_os_error().into());
                    }
                    events.push((name, unsafe { File::from_raw_fd(fd as i32) }));
                }
                self.events = events;
            }
            for (selector, (name, file)) in self.events.iter_mut().enumerate() {
                let mut data = [0u8; 24];
                file.read_exact(&mut data)?;
                let field = |i: usize| u64::from_ne_bytes(data[i..i + 8].try_into().unwrap());
                let (value, enabled, running) = (field(0), field(8), field(16));
                if running == 0 {
                    continue;
                }
                rows.push(json!({"kind":"metric","name":name,"quantity":"cumulative","value":value,"unit":"count","scope":"leader_thread","provider":"perf_event_open","selector":selector,"privilege_filter":"user","enabled_ns":enabled,"running_ns":running,"scaled":false,"group":"independent"}));
            }
        }
        instance.verify(&sample(instance.pid)?.instance)?;
        Ok(rows)
    }
}
