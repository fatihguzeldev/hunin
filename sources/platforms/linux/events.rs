// Generic perf_event_open selectors. Host support remains unknown until
// each requested event is opened against the bound thread.
use super::*;
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read},
    os::fd::FromRawFd,
};

const HARDWARE: &[&str] = &[
    "cycles",
    "instructions",
    "cache_references",
    "cache_misses",
    "branches",
    "branch_misses",
    "bus_cycles",
    "stalled_cycles_frontend",
    "stalled_cycles_backend",
    "reference_cycles",
];

#[derive(Clone, Copy, serde::Serialize)]
pub(crate) struct Event {
    pub name: &'static str,
    pub event_type: u32,
    pub selector: u64,
}

fn events() -> impl Iterator<Item = Event> {
    let hardware = HARDWARE.iter().enumerate().map(|(selector, &name)| Event {
        name,
        event_type: 0,
        selector: selector as u64,
    });
    // PERF_TYPE_HW_CACHE encodes cache, operation, and result in three bytes.
    // Keep the names explicit so callers can distinguish misses from accesses.
    let cache = [
        ("l1d_reads", 0, 0, 0),
        ("l1d_read_misses", 0, 0, 1),
        ("l1d_writes", 0, 1, 0),
        ("l1d_write_misses", 0, 1, 1),
        ("l1i_reads", 1, 0, 0),
        ("l1i_read_misses", 1, 0, 1),
        ("llc_reads", 2, 0, 0),
        ("llc_read_misses", 2, 0, 1),
        ("llc_writes", 2, 1, 0),
        ("llc_write_misses", 2, 1, 1),
        ("dtlb_reads", 3, 0, 0),
        ("dtlb_read_misses", 3, 0, 1),
        ("dtlb_writes", 3, 1, 0),
        ("dtlb_write_misses", 3, 1, 1),
        ("itlb_reads", 4, 0, 0),
        ("itlb_read_misses", 4, 0, 1),
        ("bpu_reads", 5, 0, 0),
        ("bpu_read_misses", 5, 0, 1),
        ("node_reads", 6, 0, 0),
        ("node_read_misses", 6, 0, 1),
    ]
    .into_iter()
    .map(|(name, kind, operation, result)| Event {
        name,
        event_type: 3,
        selector: kind | (operation << 8) | (result << 16),
    });
    hardware.chain(cache)
}

pub(crate) fn inventory() -> Value {
    json!({"provider":"perf_event_open","scope":"leader_thread","privilege_filter":"user",
        "access":"untested until requested","events":events().collect::<Vec<_>>()})
}

pub(crate) fn defaults() -> Vec<Event> {
    events().take(6).collect()
}

pub(crate) fn selection(plan: &Value) -> Result<Vec<Event>> {
    let Some(selection) = plan.get("linux_events") else {
        return Ok(defaults());
    };
    let selected = selection
        .as_array()
        .context("linux_events must be an array")?;
    ensure!(!selected.is_empty(), "expected at least one Linux event");
    let mut seen = BTreeSet::new();
    selected
        .iter()
        .map(|name| {
            let name = name.as_str().context("expected a Linux event name")?;
            ensure!(seen.insert(name), "duplicate Linux event {name}");
            events()
                .find(|e| e.name == name)
                .with_context(|| format!("unknown Linux event {name}"))
        })
        .collect()
}

#[test]
fn cache_selector_keeps_operation_and_result_bytes_separate() {
    let chosen =
        selection(&json!({"linux_events":["dtlb_write_misses","stalled_cycles_frontend"]}))
            .unwrap();
    assert_eq!((chosen[0].event_type, chosen[0].selector), (3, 0x010103));
    assert_eq!((chosen[1].event_type, chosen[1].selector), (0, 7));
    assert_eq!(defaults().len(), 6);
    for invalid in [
        json!([]),
        json!(["cycles", "cycles"]),
        json!(["9999"]),
        json!([2]),
    ] {
        assert!(selection(&json!({"linux_events":invalid})).is_err());
    }
}

impl Event {
    fn open(self, pid: u32) -> io::Result<File> {
        // perf_event_attr v0, task scope, user space, time enabled/running.
        if !cfg!(target_endian = "little") {
            return Err(io::Error::other("requires little-endian perf bitfields"));
        }
        let mut attr = [0u64; 8];
        attr[0] = (64u64 << 32) | u64::from(self.event_type);
        attr[1] = self.selector;
        attr[4] = 3;
        attr[5] = (1 << 5) | (1 << 6);
        let fd = unsafe {
            libc::syscall(
                libc::SYS_perf_event_open,
                attr.as_mut_ptr(),
                pid as i32,
                -1,
                -1,
                8,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_fd(fd as i32) })
    }

    fn unavailable(self, error: io::Error) -> Value {
        json!({"kind":"event","name":"counter_unavailable","event":self.name,
            "provider":"perf_event_open","event_type":self.event_type,"selector":self.selector,
            "scope":"leader_thread","reason":format!("{}: {error}",self.name),"errno":error.raw_os_error()})
    }

    fn read(self, file: &mut File) -> io::Result<Value> {
        let mut data = [0; 24];
        file.read_exact(&mut data)?;
        let field = |i| u64::from_ne_bytes(data[i..i + 8].try_into().unwrap());
        let (value, enabled, running) = (field(0), field(8), field(16));
        if running > enabled {
            return Err(io::Error::other("invalid perf scheduling times"));
        }
        let mut row = json!({"provider":"perf_event_open","scope":"leader_thread",
            "event_type":self.event_type,"selector":self.selector,"privilege_filter":"user",
            "enabled_ns":enabled,"running_ns":running,"scaled":false,"group":"independent",
            "raw_count":value,"counter_width":"unknown","reported_width":64,"extension":"kernel"});
        if running == 0 {
            row["kind"] = json!("event");
            row["name"] = json!("counter_unscheduled");
            row["event"] = json!(self.name);
        } else {
            row["kind"] = json!("metric");
            row["name"] = json!(self.name);
            row["quantity"] = json!("cumulative");
            row["unit"] = json!("count");
            row["value"] = json!(value);
            row["multiplexed"] = json!(running < enabled);
        }
        Ok(row)
    }
}

pub(crate) struct Set {
    pub selected: Vec<Event>,
    active: Option<Vec<(Event, File)>>,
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
            self.selected
                .iter()
                .filter_map(|&event| match event.open(pid) {
                    Ok(file) => Some((event, file)),
                    Err(error) => {
                        rows.push(event.unavailable(error));
                        None
                    }
                })
                .collect()
        });
        active.retain_mut(|(event, file)| match event.read(file) {
            Ok(row) => {
                rows.push(row);
                true
            }
            Err(error) => {
                rows.push(event.unavailable(error));
                false
            }
        });
    }
}

#[test]
fn a_broken_counter_does_not_discard_hardware_readings() {
    use std::os::unix::fs::FileExt;
    let fixture = tempfile::tempfile().unwrap();
    let data = [43u64, 100, 51, 45, 200, 95];
    for (i, n) in data.iter().enumerate() {
        fixture
            .write_all_at(&n.to_ne_bytes(), (8 * i) as u64)
            .unwrap();
    }
    let idle = tempfile::tempfile().unwrap();
    idle.set_len(24).unwrap();
    let chosen = defaults();
    let active = vec![
        (chosen[0], tempfile::tempfile().unwrap()),
        (chosen[1], fixture),
        (chosen[2], idle),
    ];
    let mut set = Set {
        selected: chosen,
        active: Some(active),
    };
    let mut rows = Vec::new();
    set.read(1, &mut rows);
    assert_eq!(rows[0]["event"], "cycles");
    assert_eq!(rows[0]["name"], "counter_unavailable");
    assert_eq!(rows[1]["name"], "instructions");
    assert_eq!(rows[1]["value"], 43);
    assert_eq!(rows[1]["enabled_ns"], 100);
    assert_eq!(rows[1]["running_ns"], 51);
    assert_eq!(rows[1]["multiplexed"], true);
    assert_eq!(rows[1]["scaled"], false);
    assert_eq!(rows[2]["name"], "counter_unscheduled");
    assert!(rows[2]["value"].is_null());
    rows.clear();
    set.read(1, &mut rows);
    assert_eq!(rows[0]["name"], "instructions");
    assert_eq!(rows[0]["value"], 45);
    assert!(!rows.iter().any(|r| r["event"] == "cycles"));
}
