//! Reconstruct a bounded stack from copied machine state after the thread
//! has resumed. Raw stack memory and registers are never serialized.
use anyhow::{Result, ensure};
use framehop::{CacheNative, ExplicitModuleSectionInfo, Module, UnwindRegsNative, UnwinderNative};
use object::{Object, ObjectSection};
use serde_json::{Value, json};
use std::ops::Range;

pub(crate) const STACK_BYTES: usize = 64 << 10;
pub(crate) const THREADS: usize = 64;

pub(crate) struct Snapshot {
    pub pc: u64,
    pub sp: u64,
    pub regs: UnwindRegsNative,
    pub stack: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct Walker {
    unwinder: UnwinderNative<Vec<u8>>,
    cache: CacheNative,
    ranges: Vec<Range<u64>>,
}

impl Walker {
    pub fn add(
        &mut self,
        name: &str,
        file: &object::File,
        range: Range<u64>,
        base: u64,
        svma: u64,
    ) -> Result<()> {
        let arch = if cfg!(target_arch = "aarch64") {
            object::Architecture::Aarch64
        } else {
            object::Architecture::X86_64
        };
        ensure!(
            file.architecture() == arch && file.is_little_endian(),
            "cross-architecture stack unwinding unavailable"
        );
        ensure!(
            range.start >= base
                && range.end > range.start
                && self
                    .ranges
                    .iter()
                    .all(|r| r.end <= range.start || r.start >= range.end),
            "invalid or overlapping executable range"
        );
        let section = |key: &str| file.section_by_name(key);
        let span =
            |key| section(key).and_then(|s| Some(s.address()..s.address().checked_add(s.size())?));
        let data = |key| section(key).and_then(|s| s.data().ok()).map(<[u8]>::to_vec);
        let sections = ExplicitModuleSectionInfo {
            base_svma: svma,
            text_svma: span(".text"),
            #[cfg(target_os = "macos")]
            text: data(".text"),
            stubs_svma: span("__stubs"),
            stub_helper_svma: span("__stub_helper"),
            got_svma: span(".got"),
            unwind_info: data("__unwind_info"),
            eh_frame: data(".eh_frame"),
            eh_frame_svma: span(".eh_frame"),
            eh_frame_hdr: data(".eh_frame_hdr"),
            eh_frame_hdr_svma: span(".eh_frame_hdr"),
            debug_frame: data(".debug_frame"),
            ..Default::default()
        };
        if sections.eh_frame.is_some()
            || sections.debug_frame.is_some()
            || sections.unwind_info.is_some()
        {
            self.unwinder
                .add_module(Module::new(name.to_owned(), range.clone(), base, sections));
            self.ranges.push(range);
        }
        Ok(())
    }

    pub fn walk(&mut self, snapshot: Snapshot) -> Value {
        let Snapshot {
            pc,
            sp,
            regs,
            stack: bytes,
        } = snapshot;
        let mut read = |address: u64| {
            let offset = address.checked_sub(sp).ok_or(())? as usize;
            let word = bytes.get(offset..).and_then(|s| s.get(..8)).ok_or(())?;
            Ok(u64::from_le_bytes(word.try_into().unwrap()))
        };
        let mut iter = self
            .unwinder
            .iter_frames(pc, regs, &mut self.cache, &mut read);
        let mut stack = Vec::new();
        let gap = loop {
            match iter.next() {
                Ok(Some(frame)) => {
                    if stack.len() == 128 {
                        break Some("stack depth limit".to_owned());
                    }
                    let lookup = frame.address_for_lookup();
                    stack.push(json!({"address":format!("0x{:x}",frame.address()),
                        "return_address":frame.is_return_address(),"name":null}));
                    if !self.ranges.iter().any(|r| r.contains(&lookup)) {
                        break Some("missing verified unwind image".into());
                    }
                }
                Ok(None) => break None,
                Err(framehop::Error::CouldNotReadStack(_)) => {
                    break Some("outside captured stack bytes".into());
                }
                Err(e) => break Some(e.to_string()),
            }
        };
        stack.reverse();
        json!({"kind":"sample","name":"wall","unit":"count","value":1,
            "scope":"thread","population":"selected user threads, running or waiting",
            "ip":format!("0x{pc:x}"),"stack":stack,"stack_order":"root_to_leaf",
            "unwinder":"framehop, image unwind tables with frame pointer fallback",
            "depth_limit":128,"stack_bytes_read":bytes.len(),"truncated":gap.is_some(),"unwind_gap":gap})
    }
}
