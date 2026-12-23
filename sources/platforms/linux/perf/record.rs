// perf_event_open(2) PERF_RECORD_* for the one sample_type in ring.rs.
// Non-sample records carry TID, TIME, CPU as a sample_id_all trailer.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

const LOST: u32 = 2;
const THROTTLE: u32 = 5;
const UNTHROTTLE: u32 = 6;
const SAMPLE: u32 = 9;
const LOST_SAMPLES: u32 = 13;
const SWITCH: u32 = 14;

fn number(bytes: &[u8], offset: usize) -> u64 {
    u64::from_ne_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

struct Switch {
    out: bool,
    cpu: u32,
    stamp: u64,
    preempt: bool,
}

#[derive(Default)]
pub(super) struct Trace {
    last: Option<Switch>,
    pub lost: u64,
    pub samples: u64,
    pub switches: u64,
}

impl Trace {
    pub fn interrupt(&mut self) -> Option<u64> {
        self.last.take().map(|s| s.stamp)
    }

    fn switch(&mut self, misc: u16, cpu: u32, stamp: u64) -> Result<Value> {
        let out = misc & (1 << 13) != 0;
        let preempt = misc & (1 << 14) != 0;
        ensure!(out || !preempt, "preemption flag on switch-in");
        let mut row = json!({"kind":"event","name":if out {"switch_out"} else {"switch_in"}});
        if out {
            row["preemption_reported"] = json!(preempt);
        }
        self.switches += 1;
        if let Some(prev) = self.last.replace(Switch {
            out,
            cpu,
            stamp,
            preempt,
        }) {
            if prev.out == out || stamp < prev.stamp || (out && prev.cpu != cpu) {
                row["gap"] = json!("missing or inconsistent switch");
                row["uncertain_after_ns"] = json!(prev.stamp);
            } else {
                row["interval_start_ns"] = json!(prev.stamp);
                row["start_cpu"] = json!(prev.cpu);
                if out {
                    row["scheduled_ns"] = json!(stamp - prev.stamp);
                } else {
                    row["off_cpu_ns"] = json!(stamp - prev.stamp);
                    row["preemption_reported"] = json!(prev.preempt);
                    row["migrated"] = json!(prev.cpu != cpu);
                }
            }
        }
        Ok(row)
    }

    pub fn next(&mut self, bytes: &mut &[u8], pid: u32, tid: u32, origin: u64) -> Result<Value> {
        ensure!(bytes.len() >= 8, "partial perf header");
        let kind = u32::from_ne_bytes(bytes[..4].try_into()?);
        let misc = u16::from_ne_bytes(bytes[4..6].try_into()?);
        let size = u16::from_ne_bytes(bytes[6..8].try_into()?) as usize;
        ensure!(
            (32..=bytes.len()).contains(&size) && size.is_multiple_of(8),
            "invalid perf record size"
        );
        let body = &bytes[8..size];
        *bytes = &bytes[size..];
        let fields = if kind == SAMPLE {
            ensure!(body.len() >= 48, "short perf sample");
            &body[8..32]
        } else {
            &body[body.len() - 24..]
        };
        ensure!(
            u32::from_ne_bytes(fields[..4].try_into()?) == pid
                && u32::from_ne_bytes(fields[4..8].try_into()?) == tid,
            "unexpected perf task identity"
        );
        let time = number(fields, 8);
        let stamp = time
            .checked_sub(origin)
            .context("perf time before session")?;
        let cpu = u32::from_ne_bytes(fields[16..20].try_into()?);
        let mut row = match kind {
            SAMPLE => {
                let ip = number(body, 0);
                ensure!(misc & 7 == 2 && ip != 0, "expected user perf sample");
                let count = number(body, 40);
                ensure!(
                    count == ((body.len() - 48) / 8) as u64,
                    "invalid perf callchain length"
                );
                let mut stack = Vec::new();
                for frame in body[48..].chunks_exact(8) {
                    let pc = number(frame, 0);
                    if pc == (-512i64) as u64 {
                        // PERF_CONTEXT_USER
                        continue;
                    }
                    ensure!(pc < (-4095i64) as u64, "unexpected callchain context");
                    if pc != 0 {
                        stack.push(pc);
                    }
                }
                if stack.first() != Some(&ip) {
                    stack.insert(0, ip);
                }
                let truncated = stack.len() > 128;
                stack.truncate(128);
                let stack: Vec<_> = stack
                    .into_iter()
                    .rev()
                    .map(|pc| json!({"name":null,"address":format!("0x{pc:x}")}))
                    .collect();
                self.samples += 1;
                json!({"kind":"sample","name":"task_clock","unit":"count","value":1,
                    "period_ns":number(body,32),"ip":format!("0x{ip:x}"),"stack":stack,
                    "callchain_entries":count,"collector_truncated":truncated})
            }
            SWITCH if body.len() == 24 => self.switch(misc, cpu, stamp)?,
            LOST if body.len() == 40 => {
                let lost = number(body, 8);
                self.lost = self.lost.checked_add(lost).context("perf loss overflow")?;
                json!({"kind":"event","name":"perf_lost","gap":"lost records","count":lost,"event_id":number(body,0)})
            }
            LOST_SAMPLES if body.len() == 32 => {
                json!({"kind":"event","name":"perf_lost_samples","gap":"potentially lost samples","count":number(body,0)})
            }
            THROTTLE | UNTHROTTLE if body.len() == 48 => {
                let mut value = json!({"kind":"event","name":if kind==THROTTLE {"perf_throttle"} else {"perf_unthrottle"},
                    "event_id":number(body,8),"stream_id":number(body,16),"change_ns":number(body,0)});
                if kind == THROTTLE {
                    value["gap"] = json!("perf throttled")
                }
                value
            }
            _ => bail!("unsupported or malformed perf record {kind}"),
        };
        if kind != SWITCH && row.get("gap").is_some() {
            row["uncertain_after_ns"] = json!(self.interrupt());
        }
        row["time_ns"] = json!(stamp);
        row["source_ns"] = json!(time);
        row["cpu"] = json!(cpu);
        row["perf_type"] = json!(kind);
        row["perf_misc"] = json!(misc);
        Ok(row)
    }
}
