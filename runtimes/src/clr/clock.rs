use crate::{Error, Result, unsigned};
use hunin_core::records::{Clock, RecordTime};
use serde_json::{Map, Value};

const CLOCK: &str = "eventpipe.relative-ns";
const NANOS: u64 = 1_000_000_000;

pub fn clocks() -> Vec<Clock> {
    vec![Clock {
        id: CLOCK.into(),
        ticks_per_second: NANOS,
        description: "integer projection from trace-header QPC origin/frequency; raw ticks retained; no implicit alignment to another source".into(),
    }]
}

pub(super) struct Projection {
    frequency: u64,
    origin: i64,
}

impl Projection {
    pub fn read(document: &Map<String, Value>) -> Result<Self> {
        let frequency = unsigned(document, "frequency")?;
        if frequency == 0 {
            return Err(Error("EventPipe source frequency is zero".into()));
        }
        let origin = document
            .get("origin_qpc")
            .and_then(Value::as_i64)
            .ok_or_else(|| Error("EventPipe source origin is not signed ticks".into()))?;

        Ok(Self { frequency, origin })
    }

    pub fn time(&self, event: &Map<String, Value>) -> Result<(i64, RecordTime)> {
        let Self { frequency, origin } = *self;
        let ticks = event
            .get("time_qpc")
            .and_then(Value::as_i64)
            .ok_or_else(|| Error("EventPipe event source ticks absent".into()))?;
        let nanos = event
            .get("time_ns")
            .and_then(Value::as_i64)
            .ok_or_else(|| Error("EventPipe event projection absent".into()))?;
        let expected =
            (i128::from(ticks) - i128::from(origin)) * i128::from(NANOS) / i128::from(frequency);
        if i128::from(nanos) != expected {
            return Err(Error(
                "EventPipe nanosecond projection differs from original clock".into(),
            ));
        }
        let uncertainty = unsigned(event, "uncertainty_ns")?;
        let minimum = NANOS.div_ceil(frequency);
        if uncertainty < minimum {
            return Err(Error(
                "EventPipe projection understates source resolution".into(),
            ));
        }
        Ok((
            ticks,
            RecordTime {
                clock: CLOCK.into(),
                start: nanos,
                end: None,
                uncertainty,
            },
        ))
    }

    // the in-process helper uses stopwatch ticks. never compare relative ns
    // against raw ticks or infer a conversion between different frequencies.
    pub fn work_window(&self, report: &Value) -> Option<std::ops::Range<i64>> {
        let start = report["work_start_qpc"].as_i64()?;
        let end = report["work_end_qpc"].as_i64()?;
        (report["helper_frequency"].as_u64()? == self.frequency && start <= end)
            .then_some(start..end)
    }
}

#[test]
fn work_ticks_need_a_matching_frequency_and_ordered_boundaries() {
    let clock = Projection {
        frequency: 100,
        origin: 1,
    };
    let mut report = serde_json::json!({
        "work_start_qpc": 2, "work_end_qpc": 4, "helper_frequency": 100
    });
    assert_eq!(clock.work_window(&report), Some(2..4));
    report["helper_frequency"] = 101.into();
    assert!(clock.work_window(&report).is_none());
    report["helper_frequency"] = 100.into();
    report["work_end_qpc"] = 1.into();
    assert!(clock.work_window(&report).is_none());
}
