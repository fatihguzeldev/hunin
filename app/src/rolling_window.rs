//! A timestamp can name multiple metrics. Delayed arrivals may predate the
//! oldest element of the delivery queue.
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Window {
    times: BTreeMap<u64, usize>,
    pub evicted: u64,
    count: usize,
    pub state: &'static str,
    missed: u64,
    pub periodic: bool,
    last_gap: Option<Value>,
}

impl Window {
    pub fn insert(&mut self, time: u64, row: &Value) {
        *self.times.entry(time).or_default() += 1;
        self.count += 1;
        if let Some(missed) = row["sampling_missed_intervals"].as_u64() {
            self.periodic = true;
            self.missed = missed;
            self.last_gap = row.get("sampling_last_gap").cloned();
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
    }
    pub fn first(&self) -> Option<u64> {
        self.times.keys().next().copied()
    }
    pub fn last(&self) -> Option<u64> {
        self.times.keys().next_back().copied()
    }
    pub fn describe(&self) -> Value {
        json!({"state": self.state, "first_ns": self.first(), "last_ns": self.last(),
            "available_rows": self.count, "evictions": self.evicted,
            "missed_intervals_in_latest_generation": self.periodic.then_some(self.missed),
            "last_reported_gap": self.last_gap})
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
