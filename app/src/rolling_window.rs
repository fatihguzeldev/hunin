//! A timestamp can name multiple metrics. Delayed arrivals may predate the
//! oldest element of the delivery queue.
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

#[derive(Default)]
pub struct Window {
    times: BTreeMap<u64, usize>,
    pub evicted: u64,
    count: usize,
    pub state: &'static str,
    missed: u64,
    pub periodic: bool,
    gaps: VecDeque<Value>,
    omitted_gaps: u64,
    evicted_bounds: Option<(u64, u64)>,
}

impl Window {
    pub fn insert(&mut self, time: u64, row: &Value) {
        *self.times.entry(time).or_default() += 1;
        self.count += 1;
        if let Some(missed) = row["sampling_missed_intervals"].as_u64() {
            self.periodic = true;
            self.missed = missed;
            if let Some(gap) = row.get("sampling_last_gap")
                && self.gaps.back() != Some(gap)
            {
                if self.gaps.len() == 256 {
                    self.gaps.pop_front();
                    self.omitted_gaps += 1;
                }
                self.gaps.push_back(gap.clone());
            }
        }
        self.state = "observed";
    }
    pub fn evict(&mut self, time: u64) {
        let n = self.times.get_mut(&time).expect("retained timestamp");
        *n -= 1;
        if *n == 0 {
            self.times.remove(&time);
        }
        self.count -= 1;
        self.evicted += 1;
        let range = self.evicted_bounds.get_or_insert((time, time));
        range.0 = range.0.min(time);
        range.1 = range.1.max(time);
    }
    pub fn first(&self) -> Option<u64> {
        self.times.keys().next().copied()
    }
    pub fn last(&self) -> Option<u64> {
        self.times.keys().next_back().copied()
    }
    pub fn selection(&self, selected: &Window, start: u64, end: u64) -> Value {
        let gaps: Vec<_> = self
            .gaps
            .iter()
            .filter(|gap| {
                gap["after_ns"].as_u64().is_some_and(|a| a < end)
                    && gap["before_ns"].as_u64().is_some_and(|b| start < b)
            })
            .collect();
        let overlap = self
            .evicted_bounds
            .is_some_and(|(low, high)| low < end && high >= start);
        json!({"state_at_save":self.state, "first_ns":selected.first(),"last_ns":selected.last(),
            "available_rows":selected.count, "evictions_before_save": self.evicted,
            "possible_eviction_overlap":overlap, "sampling_gaps":gaps,
            "omitted_gap_history":self.omitted_gaps,
            "coverage":if overlap || !gaps.is_empty() {"partial"}else{"unknown"}})
    }
    pub fn describe(&self) -> Value {
        json!({"state": self.state, "first_ns": self.first(), "last_ns": self.last(),
            "available_rows": self.count, "evictions": self.evicted,
            "missed_intervals_in_latest_generation": self.periodic.then_some(self.missed),
            "last_reported_gap": self.gaps.back(),"omitted_gap_history":self.omitted_gaps})
    }
}

pub fn freshness(mut monitor: Value, now: Option<u64>) -> Value {
    let interval = monitor["interval_ns"].as_u64();
    if let Some(metrics) = monitor["metrics"].as_object_mut() {
        for metric in metrics.values_mut() {
            let age =
                now.and_then(|now| now.checked_sub(metric["received_monotonic_ns"].as_u64()?));
            metric["receipt_age_ns"] = json!(age);
            metric["freshness"] = json!(match (age, interval) {
                (Some(elapsed), Some(period))
                    if metric["periodic"] == true && elapsed >= period =>
                    "stale",
                (Some(_), Some(_)) if metric["periodic"] == true =>
                    "received within polling interval",
                _ => "unknown",
            });
        }
    }
    monitor
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_interval_keeps_loss_even_when_the_next_read_falls_outside() {
        let mut live = Window::default();
        live.insert(10,&json!({"sampling_missed_intervals":2,"sampling_last_gap":{"after_ns":4,"before_ns":10}}));
        let empty = Window::default();
        assert_eq!(live.selection(&empty, 5, 9)["coverage"], "partial");
        assert_eq!(live.selection(&empty, 11, 15)["coverage"], "unknown");
        live.evict(10);
        let lost = live.selection(&empty, 10, 11);
        assert_eq!(lost["coverage"], "partial");
        assert_eq!(lost["available_rows"], 0);
        assert_eq!(lost["evictions_before_save"], 1);
    }
    #[test]
    fn bounds_follow_retained_members_and_age_uses_receipt_time() {
        let mut window = Window::default();
        for time in [8, 2, 2, 4] {
            window.insert(time, &Value::Null);
        }
        window.evict(8);
        window.evict(2);
        assert_eq!((window.first(), window.last()), (Some(2), Some(4)));
        window.evict(2);
        assert_eq!(window.first(), Some(4));
        let report =
            json!({"interval_ns":4,"metrics":{"x":{"periodic":true,"received_monotonic_ns":10}}});
        assert_eq!(
            freshness(report.clone(), Some(14))["metrics"]["x"]["freshness"],
            "stale"
        );
        assert_eq!(
            freshness(report, Some(9))["metrics"]["x"]["freshness"],
            "unknown"
        );
    }
}
