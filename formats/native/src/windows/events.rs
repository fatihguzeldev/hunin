use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub(super) const PROCESS: u128 = 0x3d6fa8d0_fe05_11d0_9dda_00c04fd7ba7c;
pub(super) const THREAD: u128 = 0x3d6fa8d1_fe05_11d0_9dda_00c04fd7ba7c;
pub(super) const IMAGE: u128 = 0x2cb15d1d_5fc1_11d2_abe1_00a0c911f518;
pub(super) const STACK: u128 = 0xdef2fe46_7bd6_4b80_bd94_f57fe20d0ce3;
pub(super) const PERF: u128 = 0xce1dbfb4_137e_4da6_87b0_3f59aa102cbc;

pub(super) struct Header {
    pub provider: u128,
    pub opcode: u8,
    pub version: u8,
    pub width: usize,
    pub ticks: u64,
    pub pid: u32,
    pub tid: u32,
    pub cpu: u16,
}

pub(super) fn word(bytes: &[u8], offset: usize, width: usize) -> Result<u64> {
    let data = bytes
        .get(offset..offset + width)
        .context("short ETW field")?;
    Ok(if width == 4 {
        u32::from_le_bytes(data.try_into()?) as u64
    } else {
        u64::from_le_bytes(data.try_into()?)
    })
}

pub(super) fn wide(bytes: &[u8]) -> Result<String> {
    let mut chars = Vec::new();
    for pair in bytes.chunks_exact(2) {
        let ch = u16::from_le_bytes([pair[0], pair[1]]);
        if ch == 0 {
            return Ok(String::from_utf16_lossy(&chars));
        }
        chars.push(ch)
    }
    anyhow::bail!("unterminated image path")
}

impl Header {
    // The kernel may log an event on a different process's thread. The
    // payload owners and the header context remain separate.
    pub fn decode(&self, data: &[u8]) -> Result<Option<Value>> {
        let w = self.width;
        ensure!(matches!(w, 4 | 8), "unsupported ETW pointer size");
        let (op, v) = (self.opcode, self.version);
        let d = |offset| word(data, offset, 4);
        let p = |offset| word(data, offset, w);
        let mut row = match (self.provider, op) {
            (PROCESS, 1..=4 | 39) => {
                ensure!((2..=4).contains(&v), "unsupported process event");
                json!({"kind":"windows.etw.process","name":boundary(op),"process_key":p(0)?,"pid":d(w)?,"parent_pid":d(w+4)?,
                       "session_id":d(w+8)?,"exit_status":d(w+12)? as u32 as i32})
            }
            (THREAD, 1..=4) => {
                ensure!((1..=4).contains(&v), "unsupported thread event");
                let mut event = json!({"kind":"windows.etw.thread","name":boundary(op),"pid":d(0)?,"tid":d(4)?});
                if v >= 3 {
                    ensure!(data.len() >= 16 + 7 * w, "truncated thread event");
                    event["affinity"] = json!(p(8 + 4 * w)?);
                    event["win32_start_address"] = json!(p(8 + 5 * w)?);
                    event["base_priority"] = json!(data[12 + 7 * w]);
                }
                event
            }
            (IMAGE, 2..=4 | 10) => {
                ensure!(matches!(v, 2 | 3), "unsupported image event");
                let base = p(0)?;
                let size = p(w)?;
                ensure!(
                    size > 0 && base.checked_add(size).is_some(),
                    "invalid image range"
                );
                let path = wide(data.get(3 * w + 32..).context("short image event")?)?;
                json!({"kind":"windows.etw.image","name":boundary(op),"pid":d(w*2)?,"base":base,"size":size,
                    "checksum":d(w*2+4)?,"time_date_stamp":d(w*2+8)?,"default_base":p(w*2+16)?,"path":path})
            }
            (PERF, 46) => {
                ensure!(v <= 2 && data.len() == w + 8, "unsupported sampled profile");
                json!({"kind":"windows.etw.sample","name":"cpu","address":p(0)?,"tid":d(w)?,
                    "unused_count":d(w+4)?,"value":1,"unit":"count"})
            }
            (STACK, 32) => {
                ensure!(
                    v == 2
                        && data.len() > 16
                        && (data.len() - 16).is_multiple_of(w)
                        && (data.len() - 16) / w <= 192,
                    "unsupported stack walk"
                );
                let addresses = (16..data.len())
                    .step_by(w)
                    .map(p)
                    .collect::<Result<Vec<_>>>()?;
                json!({"kind":"windows.etw.stack","name":"StackWalk","event_qpc":word(data,0,8)?,
                       "pid":d(8)?,"tid":d(12)?,"addresses_leaf_first":addresses})
            }
            (THREAD, 36) => {
                ensure!(
                    matches!(v, 2..=4) && data.len() >= 24,
                    "unsupported context switch"
                );
                json!({"kind":"windows.etw.switch","name":"CSwitch","tid":d(0)?,"old_tid":d(4)?,
                    "new_priority":data[8] as i8,"old_priority":data[9] as i8,"previous_c_state":data[10],
                    "old_wait_reason":data[12] as i8,"old_wait_mode":data[13] as i8,
                    "old_state":data[14] as i8,"old_ideal_processor":data[15] as i8,"new_wait_time":d(16)?})
            }
            (THREAD, 50) => {
                ensure!(
                    matches!(v, 2..=4) && data.len() >= 8,
                    "unsupported ready thread"
                );
                json!({"kind":"windows.etw.ready","name":"ReadyThread","tid":d(0)?,"adjust_reason":data[4] as i8,
                    "adjust_increment":data[5] as i8,"flag":data[6] as i8})
            }
            _ => match super::io::decode(self, data)? {
                Some(row) => row,
                None => return Ok(None),
            },
        };
        row["provider"] = json!(uuid::Uuid::from_u128(self.provider).to_string());
        row["opcode"] = json!(op);
        row["version"] = json!(v);
        row["pointer_width"] = json!(w);
        row["qpc"] = json!(self.ticks);
        row["cpu"] = json!(self.cpu);
        row["header_pid"] = json!(self.pid);
        row["header_tid"] = json!(self.tid);
        Ok(Some(row))
    }
}

fn boundary(opcode: u8) -> &'static str {
    match opcode {
        1 => "Start",
        2 => "End",
        3 => "DCStart",
        4 => "DCEnd",
        10 => "Load",
        _ => "Defunct",
    }
}
