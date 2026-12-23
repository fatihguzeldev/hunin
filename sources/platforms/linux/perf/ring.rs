// Writable perf rings let the consumer acknowledge records explicitly. No
// inheritance: each fd follows exactly one task, even across CPU migrations.
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::{self, Read},
    os::fd::{AsRawFd, FromRawFd},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

const FORMAT_LOST: u64 = 1 << 4;
const DISABLED: u64 = 1;
const USER_ONLY: u64 = (1 << 5) | (1 << 6) | (1 << 21); // exclude_kernel, hv, callchain_kernel
const SAMPLE_ID_ALL: u64 = 1 << 18;
const USE_CLOCKID: u64 = 1 << 25;
const COMM_EXEC: u64 = (1 << 9) | (1 << 24); // COMM and COMM_EXEC
const CONTEXT_SWITCH: u64 = 1 << 26;

pub(super) struct Ring {
    event: File,
    memory: *mut u8,
    page: usize,
    capacity: usize,
    final_loss: bool,
}

impl Drop for Ring {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.memory.cast(), self.page + self.capacity) };
    }
}

impl Ring {
    pub fn open(tid: u32, period: u64, sampling: Option<&super::Sampling>) -> Result<Self> {
        // The sample fields are decoded in kernel order in record.rs.
        ensure!(
            cfg!(target_endian = "little"),
            "requires little-endian perf bitfields"
        );
        let mut attr = if let Some(sampling) = sampling {
            let mut attr = sampling.event.attr(true);
            attr[2] = sampling.period;
            attr[5] |= sampling.precise_ip << 15;
            attr
        } else {
            let mut attr = [0; 17];
            attr[0] = (112 << 32) | 1;
            attr[1] = 1;
            attr[2] = period;
            attr
        };
        attr[3] = 1 | 2 | 4 | 32 | 128; // IP, TID, TIME, CALLCHAIN, CPU
        if !sampling.is_some_and(super::Sampling::omit_period) {
            attr[3] |= 256; // PERF_SAMPLE_PERIOD
        }
        attr[4] = 3 | FORMAT_LOST; // time_enabled, time_running
        attr[5] |= DISABLED | USER_ONLY | SAMPLE_ID_ALL | USE_CLOCKID | CONTEXT_SWITCH | COMM_EXEC;
        attr[11] = (libc::CLOCK_MONOTONIC as u64) << 32;
        let tid = i32::try_from(tid)?;
        loop {
            let fd = unsafe {
                libc::syscall(libc::SYS_perf_event_open, attr.as_mut_ptr(), tid, -1, -1, 8)
            };
            if fd >= 0 {
                let file = unsafe { File::from_raw_fd(fd as i32) };
                return Self::map(file, attr[4] & FORMAT_LOST != 0);
            }
            let e = io::Error::last_os_error();
            // Before Linux 6.0, loss was only reported inline.
            if e.raw_os_error() == Some(libc::EINVAL) && attr[4] & FORMAT_LOST != 0 {
                attr[4] &= !FORMAT_LOST;
            } else {
                anyhow::bail!("perf_event_open for thread {tid}: {e}");
            }
        }
    }

    fn map(event: File, final_loss: bool) -> Result<Self> {
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })?;
        ensure!(page >= 4096 && page.is_power_of_two(), "invalid page size");
        let capacity = page.max(32 << 10);
        let memory = unsafe {
            libc::mmap(
                ptr::null_mut(),
                page + capacity,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                event.as_raw_fd(),
                0,
            )
        };
        if memory == libc::MAP_FAILED {
            return Err(io::Error::last_os_error()).context("mapping perf ring");
        }
        Ok(Self {
            event,
            memory: memory.cast(),
            page,
            capacity,
            final_loss,
        })
    }

    pub fn enable(&self, enabled: bool) -> Result<()> {
        // PERF_EVENT_IOC_ENABLE / DISABLE
        let request = if enabled { 0x2400 } else { 0x2401 };
        if unsafe { libc::ioctl(self.event.as_raw_fd(), request, 0) } < 0 {
            return Err(io::Error::last_os_error()).context("changing perf event state");
        }
        Ok(())
    }

    pub fn counts(&mut self) -> Result<(u64, u64, u64, Option<u64>)> {
        let mut bytes = [0; 32];
        let length = if self.final_loss { 32 } else { 24 };
        self.event.read_exact(&mut bytes[..length])?;
        let n = |i| u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
        Ok((n(0), n(8), n(16), self.final_loss.then(|| n(24))))
    }

    pub fn take(&mut self) -> Result<Vec<u8>> {
        // perf_event_mmap_page.data_head / data_tail are aligned and
        // shared with the kernel. Copy only bytes published before head,
        // then release tail. No borrowed data escapes the acknowledgement.
        let head = unsafe { (&*self.memory.add(1024).cast::<AtomicU64>()).load(Ordering::Acquire) };
        let consumer = unsafe { &*self.memory.add(1032).cast::<AtomicU64>() };
        let tail = consumer.load(Ordering::Relaxed);
        let len = head.wrapping_sub(tail);
        ensure!(len <= self.capacity as u64, "perf ring overrun");
        let offset = tail as usize % self.capacity;
        let mut bytes = vec![0; len as usize];
        let first = bytes.len().min(self.capacity - offset);
        unsafe {
            let data = self.memory.add(self.page);
            ptr::copy_nonoverlapping(data.add(offset), bytes.as_mut_ptr(), first);
            ptr::copy_nonoverlapping(data, bytes.as_mut_ptr().add(first), bytes.len() - first);
        }
        consumer.store(head, Ordering::Release);
        Ok(bytes)
    }
}

#[test]
fn wrapped_ring_is_drained_once_and_overruns_are_refused() {
    use std::os::unix::fs::FileExt;
    let file = tempfile::tempfile().unwrap();
    let mut ring = Ring::map(file.try_clone().unwrap(), false).unwrap();
    file.set_len((ring.page + ring.capacity) as u64).unwrap();
    let tail = (ring.capacity - 2) as u64;
    file.write_all_at(&tail.to_ne_bytes(), 1032).unwrap();
    file.write_all_at(&(tail + 6).to_ne_bytes(), 1024).unwrap();
    file.write_all_at(b"ab", ring.page as u64 + tail).unwrap();
    file.write_all_at(b"cdef", ring.page as u64).unwrap();
    assert_eq!(ring.take().unwrap(), b"abcdef");
    assert!(ring.take().unwrap().is_empty());
    file.write_all_at(&(2 * tail + 20).to_ne_bytes(), 1024)
        .unwrap();
    assert!(ring.take().is_err());
}

#[cfg(test)]
fn test_ring(pid: u32, dir: &std::path::Path) -> (super::Perf, super::Source, File, super::Task) {
    use super::{Perf, Source, Task, Trace, sample};
    use serde_json::json;
    let root = sample(pid).unwrap().instance;
    let mut source = Source::start(&json!({"id":"linux.perf","available":true}), dir).unwrap();
    let perf = Perf::arm(
        std::slice::from_mut(&mut source),
        Some(&root),
        Some((100, 1)),
        15,
        None,
    )
    .unwrap();
    let file = tempfile::tempfile().unwrap();
    let ring = Ring::map(file.try_clone().unwrap(), false).unwrap();
    file.set_len((ring.page + ring.capacity) as u64).unwrap();
    let task = Task {
        tid: pid,
        birth: 1,
        ring,
        trace: Trace::default(),
        can_resolve: true,
    };
    (perf, source, file, task)
}

#[test]
fn switch_batches_preserve_native_timestamps_and_account_for_a_failed_commit() {
    use std::os::unix::fs::FileExt;
    let pid = std::process::id();
    let dir = tempfile::tempdir().unwrap();
    let (perf, mut source, file, mut task) = test_ring(pid, dir.path());
    let mut bytes = Vec::new();
    for index in 0..130u64 {
        bytes.extend(14u32.to_ne_bytes()); // PERF_RECORD_SWITCH
        bytes.extend((((index % 2) as u16) << 13).to_ne_bytes());
        bytes.extend(32u16.to_ne_bytes());
        bytes.extend(pid.to_ne_bytes());
        bytes.extend(pid.to_ne_bytes());
        bytes.extend((index + 100).to_ne_bytes());
        bytes.extend(0u64.to_ne_bytes());
    }
    file.write_all_at(&bytes, task.ring.page as u64).unwrap();
    file.write_all_at(&(bytes.len() as u64).to_ne_bytes(), 1024)
        .unwrap();
    let mut sizes = vec![];
    perf.observe(
        &mut task,
        false,
        &mut source,
        500,
        &mut Some(&mut |id, rows| {
            assert_eq!(id, "linux.perf");
            sizes.push(rows.len());
            ensure!(rows.len() != 128, "failed group");
            assert_eq!(rows[0]["time_ns"], 128);
            assert_eq!(rows[1]["source_ns"], 229);
            assert_eq!(rows[1]["scheduled_ns"], 1);
            Ok(())
        }),
        &mut |_, _| panic!("unexpected single delivery"),
    );
    assert_eq!(sizes, [128, 2]);
    let result = source.finish(dir.path(), pid, true, 500, &mut |_, _| Ok(()));
    assert_eq!(result["observations"], 2);
    assert_eq!(result["rejected"], 128);
    assert_eq!(result["status"], "partial");
}

#[test]
fn stack_loss_differs_from_unknown_scheduling_coverage() {
    use std::os::unix::fs::FileExt;
    let pid = std::process::id();
    let dir = tempfile::tempdir().unwrap();
    let (perf, mut source, file, mut task) = test_ring(pid, dir.path());
    let mut bytes = Vec::new();
    bytes.extend(9u32.to_ne_bytes()); // PERF_RECORD_SAMPLE
    bytes.extend(2u16.to_ne_bytes()); // user, but no usable IP
    bytes.extend(56u16.to_ne_bytes());
    bytes.extend(0u64.to_ne_bytes());
    bytes.extend(pid.to_ne_bytes());
    bytes.extend(pid.to_ne_bytes());
    bytes.extend(120u64.to_ne_bytes());
    bytes.extend(0u64.to_ne_bytes());
    bytes.extend(500u64.to_ne_bytes());
    bytes.extend(0u64.to_ne_bytes());
    bytes.push(0); // partial next header
    file.write_all_at(&bytes, task.ring.page as u64).unwrap();
    file.write_all_at(&(bytes.len() as u64).to_ne_bytes(), 1024)
        .unwrap();
    // The same file supplies the final (raw, enabled, running) read.
    file.write_all_at(&100u64.to_ne_bytes(), 8).unwrap();
    file.write_all_at(&75u64.to_ne_bytes(), 16).unwrap();
    let mut rows = Vec::new();
    perf.observe(
        &mut task,
        true,
        &mut source,
        500,
        &mut None,
        &mut |_, row| {
            rows.push(row);
            Ok(())
        },
    );
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["name"], "perf_unattributed");
    assert_eq!(rows[0]["lost"], true);
    assert_eq!(rows[1]["name"], "perf_gap");
    assert_eq!(rows[1]["lost"], true);
    assert_eq!(rows[2]["name"], "perf_summary");
    assert_eq!(rows[2]["running_ns"], 75);
    assert_eq!(rows[2]["loss_unknown"], true);
    assert!(rows[2]["lost"].is_null());
}
