// An unlinked, non-inherited mapping. Only this spawn receives its FD.
// The child closes the FD in its constructor, before signalling readiness.
use crate::platforms::walk::{STACK_BYTES, Snapshot, THREADS};
use anyhow::{Context, Result, ensure};
use framehop::UnwindRegsNative;
use std::{
    ffi::CString,
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    process::Command,
    sync::atomic::{
        AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    },
    thread,
    time::{Duration, Instant},
};

const IMAGES: usize = 1024;
const STRIDE: usize = 7 + STACK_BYTES / 8;
const OFFSET: usize = 8 + IMAGES * 3;
const SIZE: usize = (OFFSET + THREADS * STRIDE) * 8;
const REQUEST: u64 = 1;
const READY: u64 = 2;
const STOP: u64 = 3;

pub(super) struct Channel(*mut AtomicU64);

pub(super) struct Batch {
    pub generation: u64,
    pub images: Vec<([u8; 16], u64)>,
    pub threads: Vec<(u64, u64, Snapshot)>,
    pub unavailable: u64,
    pub overflow: u64,
}

fn descriptor() -> io::Result<File> {
    let mut nonce = [0_u8; 16];
    if unsafe { libc::getentropy(nonce.as_mut_ptr().cast(), nonce.len()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let name = CString::new(format!("/hu-{:024x}", u128::from_ne_bytes(nonce) >> 32)).unwrap();
    let raw = unsafe {
        libc::shm_open(
            name.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
            0o600,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(raw) };
    if unsafe { libc::shm_unlink(name.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    file.set_len(SIZE as u64)?;
    let private = unsafe { libc::fcntl(raw, libc::F_DUPFD_CLOEXEC, 3) };
    if private < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(private) })
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.at(0).store(STOP, Release);
        unsafe { libc::munmap(self.0.cast(), SIZE) };
    }
}

impl Channel {
    pub fn prepare(command: &mut Command) -> Result<Self> {
        let file = descriptor().context("private stack channel")?;
        let memory = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if memory == libc::MAP_FAILED {
            return Err(io::Error::last_os_error().into());
        }
        let channel = Self(memory.cast());
        if unsafe { libc::minherit(memory, SIZE, libc::VM_INHERIT_NONE) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        command.env("HUNIN_UNWIND_FD", file.as_raw_fd().to_string());
        // Keep the descriptor close-on-exec in the coordinator. The only
        // action between fork and exec is an async-signal-safe fcntl.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(channel)
    }

    fn at(&self, i: usize) -> &AtomicU64 {
        assert!(i < SIZE / 8);
        // The mapping stays live for self, aligned and read in fixed-size
        // words. Never construct a Rust struct or slice over target data.
        unsafe { &*self.0.add(i) }
    }

    pub fn read(&mut self, pid: u32) -> Result<Batch> {
        let start = Instant::now();
        self.at(0).store(REQUEST, Release);
        let mut next_poll = Duration::from_millis(5);
        while self.at(0).load(Acquire) != READY {
            if start.elapsed() >= next_poll {
                if super::super::bsd(pid)?.pbi_status == libc::SZOMB {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH).into());
                }
                next_poll += Duration::from_millis(5);
            }
            ensure!(
                start.elapsed() < Duration::from_millis(250),
                "no stack response from prepared helper within 250 ms"
            );
            thread::sleep(Duration::from_micros(100));
        }
        self.decode(pid)
    }

    pub fn verify_owner(&self, pid: u32) -> Result<()> {
        ensure!(
            self.at(1).load(Relaxed) == u64::from(pid),
            "stack helper process changed"
        );
        Ok(())
    }

    fn decode(&self, pid: u32) -> Result<Batch> {
        self.verify_owner(pid)?;
        let word = |i| self.at(i).load(Relaxed);
        ensure!(
            word(7) == 0,
            "Mach thread enumeration or resume failed ({})",
            word(7)
        );
        let n = word(3) as usize;
        let m = word(4) as usize;
        ensure!(n <= IMAGES && m <= THREADS, "invalid stack helper counts");
        let mut batch = Batch {
            generation: word(2),
            images: Vec::with_capacity(n),
            threads: Vec::with_capacity(m),
            unavailable: word(5),
            overflow: word(6),
        };
        for i in 0..n {
            let offset = 8 + i * 3;
            let mut id = [0; 16];
            id[..8].copy_from_slice(&word(offset).to_ne_bytes());
            id[8..].copy_from_slice(&word(offset + 1).to_ne_bytes());
            batch.images.push((id, word(offset + 2)));
        }
        for i in 0..m {
            let offset = OFFSET + i * STRIDE;
            let (tid, pc, sp, fp) = (
                word(offset),
                word(offset + 1),
                word(offset + 2),
                word(offset + 3),
            );
            let bytes = word(offset + 5) as usize;
            ensure!(
                tid != 0
                    && !batch.threads.iter().any(|t| t.0 == tid)
                    && pc != 0
                    && sp != 0
                    && (1..=STACK_BYTES).contains(&bytes),
                "invalid thread snapshot"
            );
            let mut stack = Vec::with_capacity(bytes);
            for j in 0..bytes.div_ceil(8) {
                let slot = self.at(offset + 7 + j);
                stack.extend_from_slice(&slot.load(Relaxed).to_ne_bytes());
                slot.store(0, Relaxed);
            }
            stack.truncate(bytes);
            #[cfg(target_arch = "aarch64")]
            let regs = UnwindRegsNative::new_with_ptr_auth_mask(
                framehop::aarch64::PtrAuthMask::new_24_40(),
                word(offset + 4),
                sp,
                fp,
            );
            #[cfg(target_arch = "x86_64")]
            let regs = UnwindRegsNative::new(pc, sp, fp);
            batch.threads.push((
                tid,
                word(offset + 6),
                Snapshot {
                    pc,
                    sp,
                    regs,
                    stack,
                },
            ));
        }
        Ok(batch)
    }
}

#[test]
fn malformed_replies_and_stale_processes_cannot_supply_samples() {
    // Prepare only. No command is run.
    let channel = Channel::prepare(&mut Command::new("unused")).unwrap();
    let set = |i, n| channel.at(i).store(n, Relaxed);
    set(1, 123);
    assert!(channel.decode(321).is_err());
    set(4, 65);
    assert!(channel.decode(123).is_err());
    set(4, 1);
    for i in 0..3 {
        set(OFFSET + i, 42);
    }
    set(OFFSET + 5, 65537);
    assert!(channel.decode(123).is_err());
    set(OFFSET + 5, 9);
    set(OFFSET + 7, 77);
    set(OFFSET + 8, 88);
    let snapshot = channel.decode(123).unwrap().threads.pop().unwrap().2;
    assert_eq!(snapshot.stack, [77, 0, 0, 0, 0, 0, 0, 0, 88]);
    assert_eq!(channel.at(OFFSET + 7).load(Relaxed), 0);
    assert_eq!(channel.at(OFFSET + 8).load(Relaxed), 0);
}
