use super::*;
use std::os::fd::{AsRawFd, FromRawFd};

struct Member {
    event: Event,
    file: File,
    id: u64,
}

struct Reading {
    enabled: u64,
    running: u64,
    counts: Vec<u64>,
}

struct Group {
    members: Vec<Member>,
    previous: Option<Reading>,
}

fn unavailable(event: &Event, error: &io::Error) -> Value {
    let mut row = json!({"kind":"event","name":"counter_unavailable","event":event.name,
        "provider":"perf_event_open","event_type":event.event_type,"selector":event.selector,
        "scope":"leader_thread","cpu_filter":event.cpu,"reason":format!("{}: {error}",event.name),"errno":error.raw_os_error(),
        "privilege_filter":event.privilege_filter,"group":event.group,"definition":event});
    row["status"] = json!(match error.raw_os_error() {
        Some(libc::EPERM | libc::EACCES) => "access denied",
        Some(libc::EBUSY) => "resource busy",
        Some(libc::ENOENT | libc::ENODEV | libc::EOPNOTSUPP) => "event or PMU unavailable",
        Some(libc::EMFILE | libc::ENFILE | libc::ENOMEM) => "resource limit",
        _ => "open, configuration or read failed",
    });
    row
}

// Open the leader disabled, then every sibling, before enabling the set.
// Any failure drops the complete group. Unrelated groups stay available.
impl Group {
    fn open(pid: u32, events: &[Event]) -> io::Result<Self> {
        if !cfg!(target_endian = "little") {
            return Err(io::Error::other("requires little-endian perf bitfields"));
        }
        let mut members = Vec::new();
        let mut leader = -1;
        for event in events {
            let mut attr = event.attr(false);
            attr[4] = 1 | 2 | 4 | 8; // enabled, running, id, group
            if leader == -1 {
                attr[5] |= 1;
            }
            let fd = unsafe {
                libc::syscall(
                    libc::SYS_perf_event_open,
                    attr.as_mut_ptr(),
                    pid as i32,
                    event.cpu.unwrap_or(-1),
                    leader,
                    8,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let file = unsafe { File::from_raw_fd(fd as i32) };
            if leader == -1 {
                leader = file.as_raw_fd();
            }
            // PERF_EVENT_IOC_ID is encoded with a pointer-sized argument.
            let mut id = 0u64;
            if unsafe {
                libc::ioctl(
                    file.as_raw_fd(),
                    libc::_IOR::<*mut u64>(b'$' as u32, 7),
                    &mut id,
                )
            } < 0
            {
                return Err(io::Error::last_os_error());
            }
            members.push(Member {
                event: event.clone(),
                file,
                id,
            });
        }
        if unsafe { libc::ioctl(leader, libc::_IO(b'$' as u32, 0), 1) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            members,
            previous: None,
        })
    }

    fn read(&mut self) -> io::Result<Reading> {
        // A short group read must never be completed from a second instant.
        let n = self.members.len();
        let mut data = vec![0_u8; (3 + 2 * n) * 8];
        let size = self.members[0].file.read(&mut data)?;
        let word = |i: usize| u64::from_ne_bytes(data[i * 8..i * 8 + 8].try_into().unwrap());
        if size != data.len() || word(0) != n as u64 || word(2) > word(1) {
            return Err(io::Error::other("short or invalid perf group read"));
        }
        let mut counts = vec![None; n];
        for i in 0..n {
            let id = word(4 + 2 * i);
            let index = self
                .members
                .iter()
                .position(|m| m.id == id)
                .ok_or_else(|| io::Error::other("unrecognized perf event id"))?;
            if counts[index].replace(word(3 + 2 * i)).is_some() {
                return Err(io::Error::other("duplicate perf event id"));
            }
        }
        Ok(Reading {
            enabled: word(1),
            running: word(2),
            counts: counts.into_iter().map(Option::unwrap).collect(),
        })
    }

    fn publish(&mut self, now: Reading, rows: &mut Vec<Value>) {
        let prev = self.previous.as_ref();
        let reset = prev.is_some_and(|p| {
            p.enabled > now.enabled
                || p.running > now.running
                || now.running - p.running > now.enabled - p.enabled
                || p.counts.iter().zip(&now.counts).any(|(a, b)| a > b)
        });
        let mut counts = json!({});
        let mut ids = json!({});
        let mut units = json!({});
        for (index, member) in self.members.iter().enumerate() {
            counts[&member.event.name] = json!(now.counts[index]);
            ids[&member.event.name] = json!(member.id);
            units[&member.event.name] = json!(member.event.unit());
        }
        for (index, member) in self.members.iter().enumerate() {
            let e = &member.event;
            let value = now.counts[index];
            let restricted = e.cpu.is_some() || e.native["cpus"].is_string();
            let multiplexed =
                |running, enabled| (!restricted || running == enabled).then_some(running < enabled);
            let mut row = json!({"provider":"perf_event_open","cpu_filter":e.cpu,"pmu_cpus":e.native["cpus"],"scope":"leader_thread","mode":"counting",
                "event_type":e.event_type,"selector":e.selector,"config1":e.config1,"config2":e.config2,
                "privilege_filter":e.privilege_filter,"pmu":e.pmu,"kernel_event_id":member.id,
                "enabled_ns":now.enabled,"running_ns":now.running,"scaled":false,"reset":reset,
                "group":e.group.as_deref().unwrap_or("independent"),"group_size":self.members.len(),
                "counter_width":"unknown","reported_width":64,"extension":"kernel",
                "overflow":"kernel-extended, decreasing value breaks continuity","sample_period":null,
                "multiplexed":multiplexed(now.running,now.enabled),"unscheduled_ns":now.enabled-now.running,"units":{"enabled_ns":"ns","running_ns":"ns","unscheduled_ns":"ns"},
                "definition":e});
            if let Some(word) = e.config3 {
                row["config3"] = json!(word);
            }
            let raw = if e.clock() { "raw_ns" } else { "raw_count" };
            row[raw] = json!(value);
            row["units"][raw] = json!(e.unit());
            if e.clock() {
                row["clock_scope"] = json!(
                    "scheduled time including kernel. privilege_filter describes the request"
                );
            }
            if restricted {
                row["coverage_limit"] = json!(
                    "time outside the selected CPU or PMU mask and multiplexing are indistinguishable"
                );
            }
            if now.running == 0 {
                row["kind"] = json!("event");
                row["name"] = json!("counter_unscheduled");
                row["event"] = json!(e.name);
                row["reason"] = json!("zero running time, no count");
            } else {
                row["kind"] = json!("metric");
                row["name"] = json!(e.name);
                row["quantity"] = json!("cumulative");
                row["unit"] = json!(e.unit());
                row["value"] = json!(value);
                if index == 0 && e.group.is_some() {
                    row["group_values"] = counts.clone();
                    row["group_ids"] = ids.clone();
                    row["units"]["group_values"] = units.clone();
                }
            }
            if reset {
                row["reason"] = json!("count or scheduling clock discontinuity");
            } else if let Some(last) = prev {
                let running = now.running - last.running;
                let enabled = now.enabled - last.enabled;
                for key in [
                    "interval_running_ns",
                    "interval_enabled_ns",
                    "interval_unscheduled_ns",
                ] {
                    row["units"][key] = json!("ns");
                }
                row["interval_running_ns"] = json!(running);
                row["interval_enabled_ns"] = json!(enabled);
                row["interval_multiplexed"] = json!(multiplexed(running, enabled));
                row["interval_unscheduled_ns"] = json!(enabled - running);
                row["interval_scheduled"] = json!(running > 0);
                if running > 0 {
                    row["interval_raw_delta"] = json!(value - last.counts[index]);
                    row["units"]["interval_raw_delta"] = json!(e.unit());
                }
            }
            rows.push(row);
        }
        self.previous = Some(now);
    }
}

pub(crate) struct Set {
    pub selected: Vec<Event>,
    active: Option<Vec<Group>>,
}
impl Default for Set {
    fn default() -> Self {
        Self {
            selected: defaults(),
            active: None,
        }
    }
}

impl Set {
    pub fn read(&mut self, pid: u32, rows: &mut Vec<Value>) {
        let active = self.active.get_or_insert_with(|| {
            let mut partitions = Vec::<Vec<Event>>::new();
            for event in &self.selected {
                if event.group.is_some()
                    && let Some(group) = partitions.iter_mut().find(|v| v[0].group == event.group)
                {
                    group.push(event.clone());
                } else {
                    partitions.push(vec![event.clone()]);
                }
            }
            partitions
                .iter()
                .filter_map(|events| match Group::open(pid, events) {
                    Ok(group) => Some(group),
                    Err(e) => {
                        rows.extend(events.iter().map(|event| unavailable(event, &e)));
                        None
                    }
                })
                .collect()
        });
        active.retain_mut(|group| match group.read() {
            Ok(reading) => {
                group.publish(reading, rows);
                true
            }
            Err(e) => {
                rows.extend(group.members.iter().map(|m| unavailable(&m.event, &e)));
                false
            }
        });
        for row in rows {
            row["tid"] = json!(pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileExt;
    fn fixture(group: &[(&str, u64)], data: &[u64]) -> Group {
        let members = group
            .iter()
            .map(|(name, id)| Member {
                event: Event::parse(&json!({"name":name,"group":"test"})).unwrap(),
                id: *id,
                file: tempfile::tempfile().unwrap(),
            })
            .collect::<Vec<_>>();
        for (i, n) in data.iter().enumerate() {
            members[0]
                .file
                .write_all_at(&n.to_ne_bytes(), (8 * i) as u64)
                .unwrap();
        }
        Group {
            members,
            previous: None,
        }
    }

    #[test]
    fn software_times_and_faults_keep_distinct_units_in_group_and_interval() {
        let mut group = fixture(
            &[("sw_task_clock", 1), ("sw_page_faults", 2)],
            &[2, 50, 40, 2, 2, 18, 1, 2, 110, 94, 60, 1, 15, 2],
        );
        let mut rows = Vec::new();
        for _ in 0..2 {
            let reading = group.read().unwrap();
            group.publish(reading, &mut rows);
        }
        assert_eq!(rows[2]["unit"], "ns");
        assert_eq!(rows[2]["raw_ns"], 60);
        assert!(rows[2]["raw_count"].is_null());
        assert_eq!(rows[2]["interval_raw_delta"], 42);
        assert_eq!(rows[2]["units"]["interval_raw_delta"], "ns");
        assert_eq!(
            rows[2]["units"]["group_values"],
            json!({"sw_task_clock":"ns","sw_page_faults":"count"})
        );
        assert_eq!(rows[3]["interval_raw_delta"], 13);
        assert_eq!(rows[3]["units"]["interval_raw_delta"], "count");
    }
    #[test]
    fn identity_scheduling_and_discontinuity_are_observed_on_group_reads() {
        let bad = fixture(&[("branches", 1)], &[]);
        let good = fixture(
            &[("cycles", 9), ("instructions", 17)],
            &[
                2, 100, 51, 35, 17, 12, 9, 2, 130, 51, 35, 17, 12, 9, 2, 170, 91, 33, 9, 55, 17, 2,
                180, 98, 31, 9, 60, 17,
            ],
        );
        let idle = fixture(&[("cache_misses", 3)], &[1, 100, 0, 0, 3]);
        let mut set = Set {
            selected: defaults(),
            active: Some(vec![bad, good, idle]),
        };
        let mut rows = Vec::new();
        set.read(1, &mut rows);
        assert_eq!(rows[0]["name"], "counter_unavailable");
        assert_eq!(
            rows[1]["group_values"],
            json!({"cycles":12,"instructions":35})
        );
        assert_eq!(rows[2]["value"], 35);
        assert_eq!(rows[2]["multiplexed"], true);
        assert_eq!(rows[3]["name"], "counter_unscheduled");
        assert!(rows[3]["value"].is_null());
        rows.clear();
        set.read(1, &mut rows);
        assert_eq!(rows[0]["interval_scheduled"], false);
        assert!(rows[0].get("interval_raw_delta").is_none());
        rows.clear();
        set.read(1, &mut rows);
        assert_eq!(rows[0]["interval_raw_delta"], 21);
        assert_eq!(rows[0]["interval_running_ns"], 40);
        assert_eq!(rows[0]["interval_multiplexed"], false);
        rows.clear();
        set.read(1, &mut rows);
        assert!(rows.iter().all(|r| r["reset"] == true));
    }
    #[test]
    fn limited_cpu_residency_is_not_proof_of_multiplexing() {
        let mut group = fixture(&[("cycles", 5)], &[1, 120, 100, 51, 5, 1, 135, 100, 51, 5]);
        group.members[0].event.cpu = Some(0);
        let mut rows = Vec::new();
        for _ in 0..2 {
            let now = group.read().unwrap();
            group.publish(now, &mut rows);
        }
        assert_eq!(rows[0]["cpu_filter"], 0);
        assert_eq!(rows[0]["unscheduled_ns"], 20);
        assert_eq!(rows[0]["multiplexed"], Value::Null);
        assert_eq!(rows[1]["interval_unscheduled_ns"], 15);
        assert_eq!(rows[1]["interval_multiplexed"], Value::Null);
        assert_eq!(rows[1]["interval_scheduled"], false);
        assert!(rows[1].get("interval_raw_delta").is_none());
    }

    #[test]
    fn malformed_or_unbound_counter_groups_are_not_published() {
        for words in [
            &[2, 10, 4, 3, 7, 3, 7][..],
            &[2, 10, 4, 3, 8, 3, 9],
            &[2, 5, 9, 3, 7, 3, 8],
            &[2, 7, 5, 1, 7],
        ] {
            assert!(
                fixture(&[("cycles", 7), ("instructions", 8)], words)
                    .read()
                    .is_err()
            );
        }
    }
}
