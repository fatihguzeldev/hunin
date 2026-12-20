use super::ring::Ring;
use crate::native::perf::{SAMPLE_TYPE, data_pages};
use crate::process::{Error, ErrorKind, Result};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    mem,
    os::fd::{AsRawFd, FromRawFd},
};

#[repr(C)]
#[derive(Default)]
struct Attr {
    kind: u32,
    size: u32,
    config: u64,
    period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    bp_addr: u64,
    bp_len: u64,
    branch_sample_type: u64,
    sample_regs_user: u64,
    sample_stack_user: u32,
    clockid: i32,
    sample_regs_intr: u64,
    aux_watermark: u32,
    sample_max_stack: u16,
    reserved_2: u16,
    aux_sample_size: u32,
    reserved_3: u32,
    sig_data: u64,
}
const PERF_FORMAT_LOST: u64 = 1 << 4;

impl Attr {
    fn open(&mut self, tid: i32, cpu: i32, first: bool) -> Result<fs::File> {
        let raw = loop {
            let raw = unsafe {
                libc::syscall(
                    libc::SYS_perf_event_open,
                    self as *mut Attr,
                    tid,
                    cpu,
                    -1,
                    8,
                )
            };
            if raw >= 0 {
                break raw;
            }
            let error = std::io::Error::last_os_error();
            // PERF_FORMAT_LOST was added in linux 6.0. older kernels
            // support inline loss notifications but no final count.
            if first && self.read_format != 0 && error.raw_os_error() == Some(libc::EINVAL) {
                self.read_format = 0;
                continue;
            }
            return Err(Error::new(
                if error.kind() == std::io::ErrorKind::PermissionDenied {
                    ErrorKind::AccessDenied
                } else {
                    ErrorKind::CollectorFailure
                },
                format!("perf_event_open for tid {tid}: {error}"),
            ));
        };
        Ok(unsafe { fs::File::from_raw_fd(raw as i32) })
    }
}

pub(super) struct Events {
    events: Vec<fs::File>,
    enabled: bool,
    read_format: u64,
    pub(super) rings: Vec<Ring>,
}

pub(super) struct Configuration {
    pub(super) kernel_stack_limit: u16,
    pub(super) requested_stack: u16,
    pub(super) page: usize,
    pub(super) data_size: usize,
    pub(super) cpus: Vec<usize>,
    pub(super) event_count: usize,
    pub(super) read_format: u64,
}

fn threads_by_cpu(pid: u32) -> Result<BTreeMap<usize, Vec<i32>>> {
    let mut targets = BTreeMap::<usize, Vec<i32>>::new();
    let mut count = 0;
    for entry in fs::read_dir(format!("/proc/{pid}/task"))? {
        let tid = entry?
            .file_name()
            .to_str()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| Error::invalid("invalid task id"))?;
        let mut affinity: libc::cpu_set_t = unsafe { mem::zeroed() };
        if unsafe { libc::sched_getaffinity(tid, mem::size_of_val(&affinity), &mut affinity) } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let allowed = unsafe { libc::CPU_COUNT(&affinity) };
        if allowed == 0 {
            return Err(Error::new(
                ErrorKind::CollectorFailure,
                format!("tid {tid} has no schedulable cpu"),
            ));
        }
        count += allowed;
        if count > 4096 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "perf collection exceeds 4096 thread/cpu events",
            ));
        }
        for cpu in 0..libc::CPU_SETSIZE as usize {
            if unsafe { libc::CPU_ISSET(cpu, &affinity) } {
                targets.entry(cpu).or_default().push(tid);
            }
        }
    }
    if targets.is_empty() {
        return Err(Error::new(
            ErrorKind::ProcessGone,
            "target has no observable threads",
        ));
    }
    Ok(targets)
}

impl Events {
    pub(super) fn open(
        pid: u32,
        frequency: u32,
        maximum_frames: usize,
    ) -> Result<(Self, Configuration)> {
        let kernel_stack_limit: u16 = fs::read_to_string("/proc/sys/kernel/perf_event_max_stack")?
            .trim()
            .parse()
            .map_err(|_| Error::invalid("invalid kernel perf stack limit"))?;
        if kernel_stack_limit == 0 {
            return Err(Error::invalid("kernel perf stack limit is zero"));
        }
        let requested_stack = (maximum_frames as u16).min(kernel_stack_limit);
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page < 4096 || !(page as u64).is_power_of_two() {
            return Err(Error::new(
                ErrorKind::CollectorFailure,
                "unsupported perf page size",
            ));
        }
        let targets = threads_by_cpu(pid)?;
        let cpus: Vec<_> = targets.keys().copied().collect();
        let page = page as usize;
        let data_size = page * data_pages(cpus.len(), page)?;
        let mut rings = Vec::with_capacity(cpus.len());
        let mut events: Vec<fs::File> = Vec::new();
        let mut attr = Attr {
            kind: 1,
            size: mem::size_of::<Attr>() as u32,
            config: 0,
            period: 1_000_000_000 / frequency as u64,
            sample_type: SAMPLE_TYPE,
            read_format: PERF_FORMAT_LOST,
            flags: 1
                | (1 << 1)
                | (1 << 5)
                | (1 << 6)
                | (1 << 8)
                | (1 << 9)
                | (1 << 13)
                | (1 << 25)
                | (1 << 35),
            wakeup_events: 1,
            clockid: libc::CLOCK_MONOTONIC,
            sample_max_stack: requested_stack,
            ..Attr::default()
        };
        for (cpu, tids) in targets {
            // the first eligible thread on each cpu owns its ring.
            let first = events.len();
            for tid in tids {
                let fd = attr.open(tid, cpu as i32, events.is_empty())?;
                if let Some(owner) = events.get(first) {
                    let set_output = libc::_IO(b'$' as u32, 5);
                    if unsafe { libc::ioctl(fd.as_raw_fd(), set_output, owner.as_raw_fd()) } < 0 {
                        return Err(std::io::Error::last_os_error().into());
                    }
                } else {
                    rings.push(Ring::map(&fd, page, data_size)?);
                }
                events.push(fd);
            }
        }

        let config = Configuration {
            kernel_stack_limit,
            requested_stack,
            page,
            data_size,
            cpus,
            event_count: events.len(),
            read_format: attr.read_format,
        };
        Ok((
            Self {
                events,
                rings,
                enabled: false,
                read_format: attr.read_format,
            },
            config,
        ))
    }

    pub(super) fn enable(&mut self) -> Result<()> {
        for fd in &self.events {
            if unsafe { libc::ioctl(fd.as_raw_fd(), libc::_IO(b'$' as u32, 0), 0) } < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }

        self.enabled = true;
        Ok(())
    }

    pub(super) fn disable(&mut self) -> Result<()> {
        for fd in &self.events {
            if unsafe { libc::ioctl(fd.as_raw_fd(), libc::_IO(b'$' as u32, 1), 0) } < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        self.enabled = false;
        Ok(())
    }

    pub(super) fn lost(&mut self) -> Result<u64> {
        let mut total = 0u64;
        if self.read_format == PERF_FORMAT_LOST {
            for event in &mut self.events {
                let mut counters = [0; 16]; // value, lost
                event.read_exact(&mut counters)?;
                total = total
                    .checked_add(u64::from_ne_bytes(counters[8..].try_into().unwrap()))
                    .ok_or_else(|| Error::invalid("perf loss count overflow"))?;
            }
        }
        Ok(total)
    }
}
impl Drop for Events {
    fn drop(&mut self) {
        if self.enabled {
            for fd in &self.events {
                unsafe {
                    libc::ioctl(fd.as_raw_fd(), libc::_IO(b'$' as u32, 1), 0);
                }
            }
        }
    }
}
