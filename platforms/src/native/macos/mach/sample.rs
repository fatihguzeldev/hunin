use super::Task;
use crate::{
    native::{Frame, Image, Language, Profile, Sample},
    process::{Error, ErrorKind, Result},
};
use framehop::{CacheNative, ExplicitModuleSectionInfo, Module, UnwindRegsNative, UnwinderNative};
use mach2::{mach_port::mach_port_deallocate, traps::mach_task_self};
use object::{Object, ObjectSection, ObjectSegment};
use serde_json::json;
use std::{collections::HashMap, io::Read, path::Path, time::Instant};

#[derive(Default, Clone, Copy)]
#[repr(C)]
struct Worker {
    id: u64,
    cpu_us: u64,
    port: u32,
    running: i32,
}
#[derive(Default)]
#[repr(C)]
struct Snapshot {
    pc: u64,
    sp: u64,
    fp: u64,
    lr: u64,
    bytes: u64,
}
#[derive(Default)]
#[repr(C)]
struct Scan {
    count: u32,
    unavailable: u32,
    over_capacity: u32,
}
unsafe extern "C" {
    fn hunin_threads(task: u32, out: *mut Worker, capacity: u32, scan: *mut Scan) -> i32;
    fn hunin_snapshot(task: u32, port: u32, out: *mut Snapshot, stack: *mut u8, size: usize)
    -> i32;
}
struct Workers {
    slots: Vec<Worker>,
    active: usize,
}

impl Workers {
    fn read(&mut self, task: u32) -> (i32, Scan) {
        debug_assert_eq!(self.active, 0);
        let mut scan = Scan::default();
        // safety: c writes at most the slot count. only the returned prefix
        // owns thread send rights, including on partial scans.
        let kr = unsafe {
            hunin_threads(
                task,
                self.slots.as_mut_ptr(),
                self.slots.len() as u32,
                &mut scan,
            )
        };
        self.active = scan.count as usize;
        (kr, scan)
    }

    fn release(&mut self) {
        for w in &self.slots[..self.active] {
            // safety: each successful acquisition owns one send right.
            unsafe {
                mach_port_deallocate(mach_task_self(), w.port);
            }
        }
        self.active = 0;
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.release();
    }
}

pub(in crate::native) struct Program {
    uuid: [u8; 16],
    size: u64,
    sections: ExplicitModuleSectionInfo<Vec<u8>>,
}

fn unsupported(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorKind::UnsupportedFormat, e.to_string())
}

impl Program {
    pub(in crate::native) fn read(path: &Path) -> Result<Self> {
        let mut bytes = vec![];
        use std::os::unix::fs::OpenOptionsExt;
        // this validation runs before the timed launch. opening a fifo must
        // not wait for an unrelated writer to appear.
        let input = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        if !input.metadata()?.is_file() {
            return Err(unsupported("expected regular executable"));
        }
        input.take((64 << 20) + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 64 << 20 {
            return Err(unsupported("Mach-O exceeds 64 MiB launch limit"));
        }
        use object::read::macho::{FatArch, MachOFatFile32, MachOFatFile64};
        let expected = if cfg!(target_arch = "aarch64") {
            object::Architecture::Aarch64
        } else {
            object::Architecture::X86_64
        };
        let bytes = bytes.as_slice();
        fn slice<'a>(
            bytes: &'a [u8],
            arches: &[impl FatArch],
            expected: object::Architecture,
        ) -> Result<&'a [u8]> {
            arches
                .iter()
                .find(|arch| arch.architecture() == expected)
                .ok_or_else(|| unsupported("missing native Mach-O slice"))?
                .data(bytes)
                .map_err(unsupported)
        }
        let image = match object::FileKind::parse(bytes).map_err(unsupported)? {
            object::FileKind::MachOFat32 => slice(
                bytes,
                MachOFatFile32::parse(bytes).map_err(unsupported)?.arches(),
                expected,
            )?,
            object::FileKind::MachOFat64 => slice(
                bytes,
                MachOFatFile64::parse(bytes).map_err(unsupported)?.arches(),
                expected,
            )?,
            _ => bytes,
        };
        let file = object::File::parse(image).map_err(unsupported)?;
        if file.architecture() != expected
            || file.kind() != object::ObjectKind::Executable
            || file.sub_architecture().is_some()
        {
            return Err(unsupported("expected native Mach-O executable"));
        }
        let uuid = file
            .mach_uuid()
            .map_err(unsupported)?
            .ok_or_else(|| unsupported("missing Mach-O UUID"))?;
        let text = file
            .segments()
            .find(|s| s.name() == Ok(Some("__TEXT")))
            .ok_or_else(|| unsupported("missing __TEXT"))?;
        let size = text.size();
        if size == 0 || size > 64 << 20 {
            return Err(unsupported("invalid __TEXT size"));
        }
        let range = |name: &str| {
            let s = file.section_by_name(name)?;
            Some(s.address()..s.address().checked_add(s.size())?)
        };
        let section = |name: &str| {
            file.section_by_name(name)
                .and_then(|s| s.data().ok())
                .map(ToOwned::to_owned)
        };
        let sections = ExplicitModuleSectionInfo {
            base_svma: text.address(),
            text_svma: range("__text"),
            text: section("__text"),
            stubs_svma: range("__stubs"),
            stub_helper_svma: range("__stub_helper"),
            unwind_info: section("__unwind_info"),
            eh_frame: section("__eh_frame"),
            eh_frame_svma: range("__eh_frame"),
            ..Default::default()
        };
        Ok(Self {
            uuid,
            size,
            sections,
        })
    }
    pub(in crate::native) fn arm(
        self,
        task: Task,
        path: &Path,
        pid: u32,
        language: Language,
    ) -> Result<Recorder> {
        if self.uuid != task.uuid {
            return Err(Error::new(
                ErrorKind::SymbolMismatch,
                "launched image changed before Mach handshake",
            ));
        }
        let end = task
            .base
            .checked_add(self.size)
            .ok_or_else(|| unsupported("invalid image slide"))?;
        let mut unwinder = UnwinderNative::new();
        unwinder.add_module(Module::new(
            "main".into(),
            task.base..end,
            task.base,
            self.sections,
        ));
        let mut identity = String::new();
        for (i, b) in self.uuid.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                identity.push('-');
            }
            use std::fmt::Write;
            write!(identity, "{b:02X}").unwrap();
        }
        let image = Image {
            path: path.to_owned(),
            architecture: if cfg!(target_arch = "aarch64") {
                "arm64"
            } else {
                "x86_64"
            }
            .into(),
            identity_kind: "mach_uuid".into(),
            identity,
            load_address: task.base,
            file_offset: 0,
            mapped_virtual_address: None,
            end_address: Some(end - 1),
        };
        let profile = Profile {
            schema: "macos.mach.thread-progress.v1".into(),
            producer: "Mach thread snapshots".into(),
            language,
            images: vec![image],
            samples: vec![],
            aggregates: vec![],
            clock: Some("observer_elapsed_ns".into()),
            ticks_per_second: 1_000_000_000,
            period: Some(4_000_000),
            start: Some(0),
            end: None,
            issues: vec![],
            metadata: json!({"pid":pid,"scope":"launched process only, all observed threads, main executable symbols","eligibility":"running thread with CPU progress since previous scan or birth","unwind":"framehop, bounded stack snapshot, main image unwind data only"}),
        };
        Ok(Recorder {
            task,
            profile,
            unwinder,
            cache: CacheNative::default(),
            pid,
            start: Instant::now(),
            workers: Workers {
                slots: vec![Worker::default(); 1024],
                active: 0,
            },
            previous: HashMap::new(),
            next: HashMap::new(),
            frames: 0,
            incomplete_scans: 0,
            list_failures: 0,
            unavailable: 0,
            over_capacity: 0,
            snapshot_failures: 0,
            partial: 0,
            scans: 0,
            missed: 0,
        })
    }
}

pub(in crate::native) struct Recorder {
    task: Task,
    profile: Profile,
    unwinder: UnwinderNative<Vec<u8>>,
    cache: CacheNative,
    pid: u32,
    start: Instant,
    workers: Workers,
    previous: HashMap<u64, u64>,
    next: HashMap<u64, u64>,
    frames: usize,
    incomplete_scans: u64,
    list_failures: u64,
    unavailable: u64,
    over_capacity: u64,
    snapshot_failures: u64,
    partial: u64,
    scans: u64,
    missed: u64,
}

impl Recorder {
    pub(in crate::native) fn missed_intervals(&mut self, count: u64) {
        self.missed += count;
    }
    pub(in crate::native) fn scan(&mut self) {
        if self.frames >= 60000 || self.profile.samples.len() >= 16000 {
            return;
        }
        self.scans += 1;
        let (kr, scan) = self.workers.read(self.task.port);
        if kr != 0 {
            self.list_failures += 1;
            self.incomplete_scans += 1;
            return;
        }
        self.unavailable += u64::from(scan.unavailable);
        self.over_capacity += u64::from(scan.over_capacity);
        let failures = self.snapshot_failures;
        self.next.clear();
        for i in 0..self.workers.active {
            let w = self.workers.slots[i];
            self.next.insert(w.id, w.cpu_us);
            let delta = w
                .cpu_us
                .saturating_sub(self.previous.get(&w.id).copied().unwrap_or(0));
            if delta > 0 && w.running != 0 {
                self.record(&w, delta)
            }
            if self.frames >= 60000 || self.profile.samples.len() >= 16000 {
                break;
            }
        }
        self.workers.release();
        std::mem::swap(&mut self.previous, &mut self.next);
        if scan.unavailable != 0 || scan.over_capacity != 0 || failures != self.snapshot_failures {
            self.incomplete_scans += 1;
        }
    }
    fn record(&mut self, w: &Worker, delta: u64) {
        let mut registers = Snapshot::default();
        let mut stack = [0u8; 16384];
        let timestamp = self.start.elapsed().as_nanos() as u64;
        // safety: live task and thread rights; the snapshot routine writes only
        // to these two buffers and resumes before returning.
        let kr = unsafe {
            hunin_snapshot(
                self.task.port,
                w.port,
                &mut registers,
                stack.as_mut_ptr(),
                stack.len(),
            )
        };
        if kr != 0 || registers.pc == 0 {
            self.snapshot_failures += 1;
            return;
        }
        let bytes = &stack[..registers.bytes as usize];
        let mut read = |addr: u64| -> std::result::Result<u64, ()> {
            let offset = addr.checked_sub(registers.sp).ok_or(())? as usize;
            Ok(u64::from_ne_bytes(
                bytes
                    .get(offset..)
                    .and_then(|r| r.get(..8))
                    .ok_or(())?
                    .try_into()
                    .unwrap(),
            ))
        };
        #[cfg(target_arch = "aarch64")]
        let first = registers.lr;
        #[cfg(target_arch = "x86_64")]
        let first = registers.pc;
        let regs = UnwindRegsNative::new(first, registers.sp, registers.fp);
        let mut frames = vec![];
        let mut it = self
            .unwinder
            .iter_frames(registers.pc, regs, &mut self.cache, &mut read);
        let image = &self.profile.images[0];
        let partial = loop {
            let address = match it.next() {
                Ok(Some(f)) => f.address_for_lookup(),
                Ok(None) => break false,
                Err(_) => break true,
            };
            let matched = address >= image.load_address && Some(address) <= image.end_address;
            frames.push(Frame {
                address,
                alternate_addresses: vec![],
                addresses_truncated: false,
                image: matched.then_some(0),
                function: None,
                reported_function: None,
                inline_sites: vec![],
                source: None,
                resolution: if matched {
                    "unresolved"
                } else {
                    "outside main executable"
                }
                .into(),
            });
            if frames.len() == 64 {
                break true;
            }
        };
        if partial {
            self.partial += 1;
        }
        self.frames += frames.len();
        self.profile.samples.push(Sample {
            instruction_pointer: registers.pc,
            producer_fields: json!({"thread_cpu_delta_us":delta,"incomplete_walk":partial}),
            process_id: self.pid,
            timestamp,
            thread_id: w.id,
            cpu: None,
            weight: 1,
            weight_unit: "snapshot".into(),
            frames,
        });
    }
    pub(in crate::native) fn stop(mut self) -> Profile {
        self.profile.end = Some(self.start.elapsed().as_nanos() as u64);
        if self.frames >= 60000 || self.profile.samples.len() >= 16000 {
            self.profile
                .issues
                .push("Mach sample or frame budget reached".into())
        }
        if self.incomplete_scans != 0 {
            self.profile.issues.push(format!(
                "{} of {} Mach scans missed thread data",
                self.incomplete_scans, self.scans
            ))
        }
        if self.partial != 0 {
            self.profile.issues.push(format!(
                "{} of {} Mach stack walks were incomplete",
                self.partial,
                self.profile.samples.len()
            ));
        }
        let m = &mut self.profile.metadata;
        m["scans"] = self.scans.into();
        m["missed_intervals"] = self.missed.into();
        m["incomplete_scans"] = self.incomplete_scans.into();
        m["failed_thread_lists"] = self.list_failures.into();
        m["unavailable_threads"] = self.unavailable.into();
        m["threads_over_capacity"] = self.over_capacity.into();
        m["failed_snapshots"] = self.snapshot_failures.into();
        m["failed_acquisitions"] =
            (self.list_failures + self.unavailable + self.over_capacity + self.snapshot_failures)
                .into();
        m["incomplete_walks"] = self.partial.into();
        self.profile
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_reports_capacity_loss_and_reuses_only_released_slots() {
        let mut workers = Workers {
            slots: vec![],
            active: 0,
        };
        // safety: the test enumerates only the calling process.
        let task = unsafe { mach_task_self() };
        let (kr, scan) = workers.read(task);
        assert_eq!(kr, 0);
        assert_eq!(scan.count, 0);
        assert!(scan.over_capacity > 0);
        assert_eq!(scan.unavailable, 0);
        workers.slots.resize(1024, Worker::default());
        for _ in 0..2 {
            let (kr, scan) = workers.read(task);
            assert_eq!(kr, 0);
            assert!(scan.count > 0);
            workers.release();
            assert_eq!(workers.active, 0);
        }
    }

    #[test]
    fn preflight_rejects_a_fifo_without_a_writer() {
        let tmp = tempfile::tempdir().unwrap();
        let pipe = tmp.path().join("fifo");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(Program::read(&pipe).err().map(|e| e.kind));
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(),
            Some(ErrorKind::UnsupportedFormat)
        );
    }
}
