use crate::process::{Error, ErrorKind, Result};
use std::{
    fs::File,
    os::fd::AsRawFd,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

pub(super) struct Ring {
    memory: *mut u8,
    length: usize,
    data_offset: usize,
    data_size: usize,
}
// Each ring is drained by the owning collector thread; the kernel publishes head with release ordering.
unsafe impl Send for Ring {}
impl Drop for Ring {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.memory.cast(), self.length);
        }
    }
}

impl Ring {
    pub(super) fn map(fd: &File, page: usize, data_size: usize) -> Result<Self> {
        let length = page
            .checked_add(data_size)
            .filter(|_| page >= 4096 && data_size >= page)
            .ok_or_else(|| Error::invalid("invalid perf mapping size"))?;
        let memory = unsafe {
            libc::mmap(
                ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if memory == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().into());
        }

        Ok(Self {
            memory: memory.cast(),
            length,
            data_offset: page,
            data_size,
        })
    }

    pub(super) fn length(&self) -> usize {
        self.length
    }

    pub(super) fn drain(
        &mut self,
        captured_bytes: &mut u64,
        mut accept: impl FnMut(u32, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let head = unsafe { (&*self.memory.add(1024).cast::<AtomicU64>()).load(Ordering::Acquire) };
        let tail_ptr = unsafe { &*self.memory.add(1032).cast::<AtomicU64>() };
        let mut tail = tail_ptr.load(Ordering::Relaxed);
        if head.wrapping_sub(tail) > self.data_size as u64 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "perf producer overran ring buffer",
            ));
        }
        let copy = |position: u64, count: usize| -> Vec<u8> {
            (0..count)
                .map(|i| unsafe {
                    ptr::read_volatile(
                        self.memory
                            .add(self.data_offset + (position as usize + i) % self.data_size),
                    )
                })
                .collect()
        };
        while tail < head {
            if head - tail < 8 {
                return Err(Error::invalid("partial published perf record"));
            }
            let header = copy(tail, 8);
            let kind = u32::from_ne_bytes(header[..4].try_into().unwrap());
            let size = u16::from_ne_bytes(header[6..8].try_into().unwrap()) as usize;
            if size < 8 || size > self.data_size || size as u64 > head - tail {
                return Err(Error::invalid("invalid perf record length"));
            }

            *captured_bytes = captured_bytes
                .checked_add(size as u64)
                .ok_or_else(|| Error::invalid("perf captured byte count overflow"))?;
            let data = copy(tail + 8, size - 8);
            accept(kind, &data)?;
            tail += size as u64;
        }
        tail_ptr.store(tail, Ordering::Release);

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileExt;

    #[test]
    fn wrapped_record_is_acknowledged_only_after_acceptance() {
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let file = tempfile::tempfile().unwrap();
        file.set_len((page * 2) as u64).unwrap();
        let tail = page as u64 - 4;
        let head = tail + 12;
        file.write_all_at(&head.to_ne_bytes(), 1024).unwrap();
        file.write_all_at(&tail.to_ne_bytes(), 1032).unwrap();
        file.write_all_at(&9u32.to_ne_bytes(), page as u64 + tail)
            .unwrap();
        file.write_all_at(&12u16.to_ne_bytes(), page as u64 + 2)
            .unwrap();
        file.write_all_at(b"body", page as u64 + 4).unwrap();
        let mut ring = Ring::map(&file, page, page).unwrap();
        let mut bytes = [0; 8];
        let mut count = 0;
        assert!(
            ring.drain(&mut count, |_, _| Err(Error::invalid("rejected")))
                .is_err()
        );
        file.read_exact_at(&mut bytes, 1032).unwrap();
        assert_eq!(u64::from_ne_bytes(bytes), tail);
        count = 0;
        ring.drain(&mut count, |kind, data| {
            assert_eq!(kind, 9);
            assert_eq!(data, b"body");
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 12);
        file.read_exact_at(&mut bytes, 1032).unwrap();
        assert_eq!(u64::from_ne_bytes(bytes), head);
        ring.drain(&mut count, |_, _| panic!("already acknowledged"))
            .unwrap();
    }
}
