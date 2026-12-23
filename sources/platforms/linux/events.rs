// Generic perf_event_open selectors. Host support remains unknown until
// each requested event is opened against the bound thread.
use super::*;
use std::collections::BTreeSet;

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
