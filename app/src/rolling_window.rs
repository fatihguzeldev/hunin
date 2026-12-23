//! A timestamp can name multiple metrics. Delayed arrivals may predate the
//! oldest element of the delivery queue.
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    ops::Range,
};

#[derive(Default)]
pub struct Window {
    times: BTreeMap<u64, usize>,
    pub evicted: u64,
    count: usize,
    pub state: &'static str,
    missed: u64,
    pub periodic: bool,
    pub monitoring: Value,
    gaps: VecDeque<Value>,
    omitted_gaps: u64,
    evicted_bounds: Option<(i128, i128)>,
    uncertain_retained: usize,
    uncertain_omitted: usize,
}

impl Window {
    pub fn declares(&self, name: &str, row: &Value) -> bool {
        if !row["unit"].is_string() || !row["value"].is_number() {
            return false;
        }
        if let Some(counters) = self.monitoring["counters"].as_array() {
            return row["kernel_event_id"].is_u64()
                && counters.iter().any(|counter| {
                    ["name", "unit", "cpu_filter", "pmu", "privilege_filter"]
                        .iter()
                        .all(|&key| counter[key] == row[key])
                });
        }
        self.monitoring["metrics"][name] == row["unit"]
    }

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
    pub fn evict(&mut self, time: u64, bounds: (i128, i128)) {
        let n = self.times.get_mut(&time).expect("retained timestamp");
        *n -= 1;
        if *n == 0 {
            self.times.remove(&time);
        }
        self.count -= 1;
        self.evicted += 1;
        let range = self.evicted_bounds.get_or_insert(bounds);
        range.0 = range.0.min(bounds.0);
        range.1 = range.1.max(bounds.1);
    }
    // Save only by the requested timestamp. A read straddling an edge
    // can leave membership uncertain on either side of the saved interval.
    pub fn select(
        &mut self,
        time: u64,
        row: &Value,
        (low, high): (i128, i128),
        interval: Range<u64>,
    ) -> bool {
        let keep = interval.contains(&time);
        if [interval.start, interval.end]
            .into_iter()
            .any(|edge| low < i128::from(edge) && high >= i128::from(edge))
        {
            if keep {
                self.uncertain_retained += 1;
            } else {
                self.uncertain_omitted += 1;
            }
        }
        if keep {
            self.insert(time, row);
        }
        keep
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
            .is_some_and(|(low, high)| low < i128::from(end) && high >= i128::from(start));
        let uncertain = selected.uncertain_retained > 0 || selected.uncertain_omitted > 0;
        json!({"state_at_save":self.state, "first_ns":selected.first(),"last_ns":selected.last(),
            "available_rows":selected.count, "evictions_before_save": self.evicted,
            "possible_eviction_overlap":overlap, "sampling_gaps":gaps,
            "omitted_gap_history":self.omitted_gaps,
            "uncertain_membership":{"retained":selected.uncertain_retained,"omitted":selected.uncertain_omitted},
            "coverage":if overlap || uncertain || !gaps.is_empty() {"partial"}else{"unknown"}})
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
    fn evicted_reads_and_uncertain_edges_do_not_expand_saved_membership() {
        let mut live = Window::default();
        live.insert(10, &Value::Null);
        live.evict(10, (7, 10));
        let mut chosen = Window::default();
        assert_eq!(live.selection(&chosen, 6, 7)["coverage"], "unknown");
        assert_eq!(live.selection(&chosen, 7, 8)["coverage"], "partial");

        // A mapped timestamp can lie on either side of its actual occurrence.
        assert!(!chosen.select(11, &Value::Null, (10, 12), 12..15));
        assert!(chosen.select(12, &Value::Null, (12, 14), 12..15));
        assert!(chosen.select(14, &Value::Null, (13, 15), 12..15));
        assert!(!chosen.select(15, &Value::Null, (15, 16), 12..15));
        let saved = live.selection(&chosen, 12, 15);
        assert_eq!(saved["available_rows"], 2);
        assert_eq!(saved["coverage"], "partial");
        assert_eq!(
            saved["uncertain_membership"],
            json!({"retained":1, "omitted":1})
        );
    }

    #[test]
    fn saved_interval_keeps_loss_even_when_the_next_read_falls_outside() {
        let mut live = Window::default();
        live.insert(10,&json!({"sampling_missed_intervals":2,"sampling_last_gap":{"after_ns":4,"before_ns":10}}));
        let empty = Window::default();
        assert_eq!(live.selection(&empty, 5, 9)["coverage"], "partial");
        assert_eq!(live.selection(&empty, 11, 15)["coverage"], "unknown");
        live.evict(10, (10, 10));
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
        window.evict(8, (8, 8));
        window.evict(2, (2, 2));
        assert_eq!((window.first(), window.last()), (Some(2), Some(4)));
        window.evict(2, (2, 2));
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
