// perf_event_open(2) PERF_RECORD_* for the sample layouts in ring.rs.
// Non-sample records carry TID, TIME, CPU as a sample_id_all trailer.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

const LOST: u32 = 2;
const COMM: u32 = 3;
const EXIT: u32 = 4;
const THROTTLE: u32 = 5;
const UNTHROTTLE: u32 = 6;
const FORK: u32 = 7;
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
    omit_period: bool,
    pub lost: u64,
    pub samples: u64,
    pub unattributed: u64,
    pub switches: u64,
}

impl Trace {
    pub fn new(sampling: Option<&super::Sampling>) -> Self {
        Self {
            omit_period: sampling.is_some_and(super::Sampling::omit_period),
            ..Self::default()
        }
    }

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
        let frames = if self.omit_period { 40 } else { 48 };
        let fields = if kind == SAMPLE {
            ensure!(body.len() >= frames, "short perf sample");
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
        if kind == SAMPLE {
            ensure!(
                number(body, frames - 8) == ((body.len() - frames) / 8) as u64,
                "invalid perf callchain length"
            );
        }
        let mut row = match kind {
            // An overflow can arrive after the CPU has left user space.
            // Account for it without retaining an address or dropping
            // unrelated records already delivered in this same ring read.
            SAMPLE if misc & 7 != 2 || number(body, 0) == 0 => {
                self.unattributed += 1;
                json!({"kind":"event","name":"perf_unattributed",
                    "gap":if misc & 7 != 2 {"sample outside user mode"} else {"missing user instruction pointer"}})
            }
            SAMPLE => {
                let ip = number(body, 0);
                let count = number(body, frames - 8);
                let mut stack = Vec::new();
                for frame in body[frames..].chunks_exact(8) {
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
                    "resolution":"unresolved","ip":format!("0x{ip:x}"),"stack":stack,
                    "callchain_entries":count,"truncated":truncated})
            }
            COMM if body.len() >= 40 => {
                ensure!(
                    u32::from_ne_bytes(body[..4].try_into()?) == pid
                        && u32::from_ne_bytes(body[4..8].try_into()?) == tid,
                    "unexpected perf comm target"
                );
                let exec = misc & (1 << 13) != 0;
                json!({"kind":"event","name":if exec {"perf_exec"} else {"comm_changed"},"exec":exec})
            }
            FORK | EXIT if body.len() == 48 => {
                // The body describes the affected task. The sample ID
                // trailer above identifies the event's collecting thread.
                let id = |i: usize| u32::from_ne_bytes(body[i..i + 4].try_into().unwrap());
                json!({"kind":"event","name":if kind==EXIT {"perf_exit"}else{"perf_fork"},
                    "subject_pid":id(0),"parent_pid":id(4),"subject_tid":id(8),"parent_tid":id(12),
                    "change_ns":number(body,16)})
            }
            SWITCH if body.len() == 24 => self.switch(misc, cpu, stamp)?,
            // This ID names the kernel counter across many reports. The
            // project reserves event_id for one producer occurrence.
            LOST if body.len() == 40 => {
                let lost = number(body, 8);
                self.lost = self.lost.checked_add(lost).context("perf loss overflow")?;
                json!({"kind":"event","name":"perf_lost","gap":"lost records","count":lost,"kernel_event_id":number(body,0)})
            }
            LOST_SAMPLES if body.len() == 32 => {
                json!({"kind":"event","name":"perf_lost_samples","gap":"potentially lost samples","count":number(body,0)})
            }
            THROTTLE | UNTHROTTLE if body.len() == 48 => {
                let mut value = json!({"kind":"event","name":if kind==THROTTLE {"perf_throttle"} else {"perf_unthrottle"},
                    "kernel_event_id":number(body,8),"stream_id":number(body,16),"change_ns":number(body,0)});
                if kind == THROTTLE {
                    value["gap"] = json!("perf throttled")
                }
                value
            }
            _ => bail!("unsupported or malformed perf record {kind}"),
        };
        if kind == SAMPLE && !self.omit_period {
            row["period_ns"] = json!(number(body, 32));
        }
        if kind != SAMPLE && row.get("gap").is_some() {
            row["lost"] = json!(true);
            if kind != SWITCH {
                row["uncertain_after_ns"] = json!(self.interrupt());
            }
        }
        row["time_ns"] = json!(stamp);
        row["source_ns"] = json!(time);
        row["cpu"] = json!(cpu);
        row["perf_type"] = json!(kind);
        row["perf_misc"] = json!(misc);
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const OUT: u16 = 1 << 13;
    const PREEMPT: u16 = 1 << 14;
    const TASK: u64 = 41 | (42 << 32);

    fn record(kind: u32, misc: u16, fields: &[u64]) -> Vec<u8> {
        let mut data = Vec::from(kind.to_ne_bytes());
        data.extend(misc.to_ne_bytes());
        data.extend(((8 + fields.len() * 8) as u16).to_ne_bytes());
        for field in fields {
            data.extend(field.to_ne_bytes());
        }
        data
    }

    fn read(trace: &mut Trace, bytes: &[u8]) -> Value {
        trace.next(&mut &*bytes, 41, 42, 100).unwrap()
    }

    #[test]
    fn fixed_software_period_does_not_consume_the_callchain_length() {
        let sampling =
            crate::platforms::events::sampling(&json!({"event":"sw_page_faults_min","period":16}))
                .unwrap();
        let mut trace = Trace::new(Some(&sampling));
        let data = record(SAMPLE, 2, &[0x32, TASK, 127, 5, 2, 0x32, 0x11]);
        let mut sample = read(&mut trace, &data);
        sampling.describe(&mut sample);
        assert_eq!(sample["requested_period_events"], 16);
        assert_eq!(sample["period_reported"], false);
        assert!(sample["period_events"].is_null() && sample["period_ns"].is_null());
        assert_eq!(sample["stack"][0]["address"], "0x11");
        assert_eq!(sample["callchain_entries"], 2);
        let bad = record(SAMPLE, 2, &[0x32, TASK, 129, 5, 1]);
        assert!(trace.next(&mut &bad[..], 41, 42, 100).is_err());
    }

    #[test]
    fn callchain_is_root_first_and_preserves_period_and_raw_leaf() {
        let mut trace = Trace::default();
        let fields = [
            0x44,
            TASK,
            145,
            3,
            1_000_000,
            4,
            (-512i64) as u64,
            0x44,
            0x33,
            0x11,
        ];
        let sample = record(SAMPLE, 2, &fields);
        for i in 0..sample.len() {
            assert!(trace.next(&mut &sample[..i], 41, 42, 100).is_err());
        }
        assert!(trace.next(&mut &*sample, 41, 43, 100).is_err());
        assert!(trace.next(&mut &*sample, 41, 42, 146).is_err());
        assert!(
            trace
                .next(&mut &*record(SAMPLE, 2, &fields[..9]), 41, 42, 100)
                .is_err()
        );
        let row = read(&mut trace, &sample);
        assert_eq!(row["time_ns"], 45);
        assert_eq!(row["cpu"], 3);
        assert_eq!(row["period_ns"], 1_000_000);
        assert_eq!(row["stack"][0]["address"], "0x11");
        assert_eq!(row["stack"][2]["address"], "0x44");
        assert_eq!(row["stack"].as_array().unwrap().len(), 3);
        assert!(row["stack"][0]["name"].is_null());
        assert_eq!(trace.samples, 1);
    }

    #[test]
    fn unattributed_interrupts_disclose_no_address_and_keep_the_remaining_samples() {
        let mut trace = Trace::default();
        let kernel = record(SAMPLE, 1, &[0xabcd, TASK, 101, 0, 12, 1, 0xabcd]);
        let missing = record(SAMPLE, 2, &[0, TASK, 102, 0, 13, 0]);
        let user = record(SAMPLE, 2, &[0x123, TASK, 103, 0, 14, 0]);
        let bytes = [kernel, missing, user].concat();
        let mut rest = bytes.as_slice();
        for period in [12, 13] {
            let row = trace.next(&mut rest, 41, 42, 100).unwrap();
            assert_eq!(row["period_ns"], period);
            assert!(row["gap"].is_string());
            assert!(row.get("ip").is_none() && row.get("stack").is_none());
            assert!(row.get("lost").is_none());
        }
        let row = trace.next(&mut rest, 41, 42, 100).unwrap();
        assert_eq!(row["ip"], "0x123");
        assert_eq!((trace.unattributed, trace.samples), (2, 1));
        assert!(rest.is_empty());
    }

    #[test]
    fn task_events_keep_subject_and_sample_identity_separate() {
        let mut trace = Trace::default();
        let ids = [88 | (41 << 32), 99 | (42 << 32), 150, TASK, 152, 2];
        for kind in [EXIT, FORK] {
            let event = read(&mut trace, &record(kind, 0, &ids));
            assert_eq!(event["subject_tid"], 99);
            assert_eq!(event["parent_pid"], 41);
            assert_eq!(event["time_ns"], 52);
            assert_eq!(event["change_ns"], 150);
            assert!(event.get("gap").is_none());
        }
    }

    #[test]
    fn exec_and_rename_are_distinct_without_exposing_command_text() {
        let mut trace = Trace::default();
        let fields = [TASK, 0x70726f62, TASK, 180, 2];
        let exec = read(&mut trace, &record(COMM, 1 << 13, &fields));
        assert_eq!(exec["exec"], true);
        let rename = read(&mut trace, &record(COMM, 0, &fields));
        assert_eq!(rename["exec"], false);
    }

    #[test]
    fn switches_distinguish_runtime_preemption_and_migration() {
        let mut trace = Trace::default();
        let mut switch =
            |flags, stamp, cpu| read(&mut trace, &record(SWITCH, flags, &[TASK, stamp, cpu]));
        assert!(switch(0, 120, 3)["off_cpu_ns"].is_null());
        let out = switch(OUT | PREEMPT, 141, 3);
        assert_eq!(out["scheduled_ns"], 21);
        let resume = switch(0, 173, 4);
        assert_eq!(resume["preemption_reported"], true);
        assert_eq!(resume["migrated"], true);
        assert_eq!(resume["off_cpu_ns"], 32);
        let skipped = switch(0, 211, 4);
        assert!(skipped["gap"].is_string());
        assert_eq!(skipped["uncertain_after_ns"], 73);
        assert!(skipped["off_cpu_ns"].is_null());
        assert!(switch(OUT, 212, 5)["scheduled_ns"].is_null());
    }

    #[test]
    fn repeated_reports_from_one_kernel_counter_are_distinct_occurrences() {
        let mut trace = Trace::default();
        for stamp in [150, 200] {
            let lost = record(LOST, 0, &[70, 3, TASK, stamp, 2]);
            let row = read(&mut trace, &lost);
            assert_eq!(row["kernel_event_id"], 70);
            assert_eq!(row["source_ns"], stamp);
            assert!(row.get("event_id").is_none());
            for kind in [THROTTLE, UNTHROTTLE] {
                let change = record(kind, 0, &[stamp + 1, 70, 71, TASK, stamp + 2, 2]);
                let row = read(&mut trace, &change);
                assert_eq!(row["kernel_event_id"], 70);
                assert_eq!(row["stream_id"], 71);
                assert_eq!(row["source_ns"], stamp + 2);
                assert!(row.get("event_id").is_none());
            }
        }
        assert_eq!(trace.lost, 6);
    }

    #[test]
    fn neither_lost_records_nor_throttled_periods_bridge_a_switch_pair() {
        for bytes in [
            record(LOST, 0, &[70, 5, TASK, 135, 2]),
            record(LOST_SAMPLES, 0, &[1, TASK, 135, 2]),
            record(THROTTLE, 0, &[134, 70, 71, TASK, 135, 2]),
        ] {
            let mut trace = Trace::default();
            read(&mut trace, &record(SWITCH, OUT, &[TASK, 120, 2]));
            let gap = read(&mut trace, &bytes);
            assert!(gap["gap"].is_string());
            assert_eq!(gap["uncertain_after_ns"], 20);
            if gap["perf_type"] == LOST {
                assert_eq!(trace.lost, 5);
            }
            let resumed = read(&mut trace, &record(SWITCH, 0, &[TASK, 180, 2]));
            assert!(resumed["off_cpu_ns"].is_null());
        }
    }
}
