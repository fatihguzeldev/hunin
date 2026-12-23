//! A temporary tracer reads one stopped task at a time. No signal handler
//! or runtime support in the target. Detach before walking or publishing.
use super::{
    walk::{STACK_BYTES, Snapshot, THREADS, Walker},
    *,
};
use framehop::UnwindRegsNative;
use std::{
    io as os_error,
    path::Path,
    thread,
    time::{Duration, Instant},
};

fn trace(request: u32, tid: u32, addr: usize, data: usize) -> Result<()> {
    let status = unsafe { libc::ptrace(request as _, tid as i32, addr, data) };
    if status < 0 {
        return Err(os_error::Error::last_os_error().into());
    }
    Ok(())
}

fn snapshot(tid: u32) -> Result<Snapshot> {
    // NT_PRSTATUS for native ELF64. A compat task returns a different size.
    #[cfg(target_arch = "aarch64")]
    let mut raw = [0_u64; 34]; // x0..x30, sp, pc, pstate
    #[cfg(target_arch = "x86_64")]
    let mut raw = [0_u64; 27]; // struct user_regs_struct
    let size = std::mem::size_of_val(&raw);
    let mut registers = libc::iovec {
        iov_base: raw.as_mut_ptr().cast(),
        iov_len: size,
    };
    trace(
        libc::PTRACE_GETREGSET as _,
        tid,
        1,
        std::ptr::addr_of_mut!(registers) as usize,
    )
    .context("PTRACE_GETREGSET")?;
    ensure!(
        registers.iov_len == size,
        "unexpected native register layout"
    );
    #[cfg(target_arch = "aarch64")]
    let (pc, sp, regs) = {
        let mut regs = UnwindRegsNative::new(raw[30], raw[31], raw[29]);
        regs.set_callee_saved_from_sample(raw[19..29].try_into()?);
        (raw[32], raw[31], regs)
    };
    #[cfg(target_arch = "x86_64")]
    let (pc, sp, regs) = (
        raw[16],
        raw[19],
        UnwindRegsNative::new(raw[16], raw[19], raw[4]),
    );
    ensure!(sp != 0 && pc != 0, "missing native stack pointer or PC");
    // A partial kernel copy near the stack's top is normal. The walker
    // receives precisely the prefix returned by process_vm_readv.
    let mut stack = vec![0; STACK_BYTES];
    let local = libc::iovec {
        iov_base: stack.as_mut_ptr().cast(),
        iov_len: stack.len(),
    };
    let remote = libc::iovec {
        iov_base: sp as *mut _,
        iov_len: stack.len(),
    };
    let n = unsafe { libc::process_vm_readv(tid as i32, &local, 1, &remote, 1, 0) };
    if n < 0 {
        return Err(os_error::Error::last_os_error()).context("process_vm_readv");
    }
    ensure!(n > 0, "no stack bytes available");
    stack.truncate(n as usize);
    Ok(Snapshot {
        pc,
        sp,
        regs,
        stack,
    })
}

fn stopped(tid: u32, stat: &Path, birth: u64) -> Result<Snapshot> {
    trace(libc::PTRACE_SEIZE as _, tid, 0, 0)
        .context("PTRACE_SEIZE (requires permitted same-user trace access)")?;
    // A TID can have been recycled by another process before SEIZE. The
    // original task directory must still contain that lifetime before we
    // interrupt it. On mismatch the short-lived tracer exits immediately.
    ensure!(
        stat_path(stat)?.birth == birth,
        "thread changed before interrupt"
    );
    trace(libc::PTRACE_INTERRUPT as _, tid, 0, 0).context("PTRACE_INTERRUPT")?;
    let started = Instant::now();
    loop {
        // Only consume a ptrace stop. The capture coordinator owns exit
        // status even when the command exits during an observation.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let options = libc::WSTOPPED | libc::WNOHANG | libc::__WALL | libc::__WNOTHREAD;
        if unsafe { libc::waitid(libc::P_PID, tid, &mut info, options) } < 0 {
            return Err(os_error::Error::last_os_error()).context("wait for ptrace stop");
        }
        if unsafe { info.si_pid() } != 0 {
            let status = unsafe { info.si_status() };
            // PTRACE_EVENT_STOP is 128. A racing signal-delivery stop must
            // pass its original signal through on detach.
            let ours = info.si_code == libc::CLD_TRAPPED && status == (128 << 8 | libc::SIGTRAP);
            let forward = if status >> 8 == 0 { status & 255 } else { 0 };
            let result = (|| {
                ensure!(ours, "interrupted by another stop");
                ensure!(
                    stat_path(stat)?.birth == birth,
                    "thread changed before stack copy"
                );
                snapshot(tid)
            })();
            trace(libc::PTRACE_DETACH as _, tid, 0, forward as usize).context("PTRACE_DETACH")?;
            return result;
        }
        ensure!(
            started.elapsed() < Duration::from_millis(10),
            "ptrace stop timed out"
        );
        thread::sleep(Duration::from_micros(25));
    }
}

struct Reading {
    tid: u32,
    birth: Option<u64>,
    state: Option<char>,
    elapsed: u64,
    snapshot: Result<Snapshot>,
}

fn acquire(root: Instance) -> Result<Vec<Reading>> {
    let pid = root.pid;
    let current = sample(pid)?.instance;
    root.verify(&current)?;
    ensure!(
        root.image_id == current.image_id,
        "executable changed before stack acquisition"
    );
    let mut reads = Vec::new();
    let start = Instant::now();
    for entry in fs::read_dir(format!("/proc/{pid}/task"))? {
        let entry = entry?;
        let tid = entry.file_name().to_str().context("invalid TID")?.parse()?;
        let stat = entry.path().join("stat");
        let info = stat_path(&stat);
        let before = Instant::now();
        let over_limit = reads.len() >= THREADS || start.elapsed() > Duration::from_millis(50);
        let mut failed = over_limit;
        let sample = match &info {
            _ if over_limit => Err(anyhow::anyhow!("thread count or acquisition time limit")),
            Err(e) => Err(anyhow::anyhow!("thread exited or inaccessible: {e}")),
            Ok(s) if matches!(s.state, 'T' | 't' | 'D') => {
                Err(anyhow::anyhow!("target already stopped or uninterruptible"))
            }
            Ok(s) => {
                let result = stopped(tid, &stat, s.birth);
                failed = result.is_err();
                result
            }
        };
        let elapsed = before.elapsed().as_nanos() as u64;
        reads.push(Reading {
            tid,
            birth: info.as_ref().ok().map(|s| s.birth),
            state: info.ok().map(|s| s.state),
            elapsed,
            snapshot: sample,
        });
        // On an unexpected stop failure, release the temporary tracer
        // immediately. A task never awaits the next tick for cleanup.
        if failed {
            break;
        }
    }
    Ok(reads)
}

#[derive(Default)]
pub(crate) struct Unwind {
    pub inputs: Vec<Value>,
    maps: Vec<String>,
    walker: Walker,
    symbols: images::ImageSymbols,
    generation: u32,
}

impl Unwind {
    pub fn read(&mut self, root: &Instance) -> Result<Vec<Value>> {
        let pid = root.pid;
        ensure!(
            pid != std::process::id(),
            "cannot suspend the recorder itself"
        );
        let current = sample(pid)?.instance;
        root.verify(&current)?;
        ensure!(
            fs::metadata(format!("/proc/{pid}"))?.uid() == unsafe { libc::geteuid() },
            "stack sampling requires same-user access"
        );
        let maps = images::executable_maps(pid)?;
        if self.maps != maps || !self.symbols.unwind_current() {
            ensure!(self.generation < 16, "unwind mapping change limit");
            self.symbols.bind(&current, &self.inputs)?;
            self.walker = self.symbols.walker()?;
            self.maps = maps;
            self.generation += 1;
        }
        // When a tracer thread exits Linux automatically releases all its
        // ptrace relationships. No EXITKILL or fork/exec tracing is used.
        let binding = current.clone();
        let reads = thread::Builder::new()
            .spawn(move || acquire(binding))?
            .join()
            .map_err(|_| anyhow::anyhow!("tracer thread failed"))??;
        let after = sample(pid)?.instance;
        root.verify(&after)?;
        if after.image_id != current.image_id
            || images::executable_maps(pid)? != self.maps
            || !self.symbols.unwind_current()
        {
            self.maps.clear();
            return Ok(vec![
                json!({"kind":"event","scope":"process","name":"unwind_incomplete",
                "reason":"mappings changed during stack copy","discarded_threads":reads.len(),"lost":true}),
            ]);
        }
        ensure!(!reads.is_empty(), "no threads visible");
        let mut rows = Vec::new();
        for reading in reads {
            let mut row = match reading.snapshot {
                Ok(snapshot) => {
                    let mut row = self.walker.walk(snapshot);
                    self.symbols.sampled(&mut row);
                    row
                }
                Err(error) => {
                    json!({"kind":"event","name":"unwind_incomplete","scope":"thread","reason":format!("{error:#}"),"lost":true})
                }
            };
            row["tid"] = json!(reading.tid);
            row["worker"] = json!(
                reading
                    .birth
                    .map(|birth| format!("{}:{birth}", reading.tid))
            );
            row["state_before"] = json!(reading.state);
            row["acquisition_ns"] = json!(reading.elapsed);
            row["mapping_generation"] = json!(self.generation);
            if let Some(frames) = row.get_mut("stack").and_then(Value::as_array_mut) {
                for frame in frames {
                    frame["mapping_generation"] = json!(self.generation);
                }
            }
            rows.push(row);
        }
        Ok(rows)
    }
}
