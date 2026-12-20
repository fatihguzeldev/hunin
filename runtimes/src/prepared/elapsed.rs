//! subtract only timestamps from the same workload clock. the controller
//! observes a wider interval and cannot supply a missing endpoint.
use super::RuntimeKind;
use serde_json::Value;

pub fn javascript_elapsed_ns(report: &Value) -> Option<u64> {
    let start = report["workStartNs"].as_str()?.parse::<u64>().ok()?;
    let end = report["workEndNs"].as_str()?.parse::<u64>().ok()?;
    end.checked_sub(start)
}

impl RuntimeKind {
    pub fn work_elapsed_ns(self, report: &Value) -> Option<u64> {
        use RuntimeKind::*;
        match self {
            Node | Deno | Bun => javascript_elapsed_ns(report),
            CoreCLR => {
                let start = report["work_start_qpc"].as_i64()?;
                let end = report["work_end_qpc"].as_i64()?;
                let ticks = u128::try_from(i128::from(end) - i128::from(start)).ok()?;
                let frequency = u128::from(report["helper_frequency"].as_u64()?);
                u64::try_from((ticks * 1_000_000_000).checked_div(frequency)?).ok()
            }
            CPython | PyPy | CRuby | Go | HotSpot | PHP => {
                // system.nanotime has an arbitrary, possibly negative origin.
                let start = report["work_start_ns"].as_i64()?;
                let end = report["work_end_ns"].as_i64()?;
                u64::try_from(i128::from(end) - i128::from(start)).ok()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RuntimeKind::*;
    use serde_json::json;

    #[test]
    fn work_clocks_preserve_precision_and_zero_width_intervals() {
        for kind in [Node, Deno, Bun] {
            assert_eq!(
                kind.work_elapsed_ns(
                    &json!({"workStartNs":"9007199254740992","workEndNs":"9007199254740993"})
                ),
                Some(1)
            );
        }
        for kind in [CPython, PyPy, CRuby, Go, HotSpot, PHP] {
            assert_eq!(
                kind.work_elapsed_ns(&json!({"work_start_ns":3,"work_end_ns":3})),
                Some(0)
            );
            assert_eq!(
                kind.work_elapsed_ns(&json!({"work_start_ns":4,"work_end_ns":3})),
                None
            );
        }
        assert_eq!(
            HotSpot.work_elapsed_ns(&json!({"work_start_ns":-3,"work_end_ns":2})),
            Some(5)
        );
        assert_eq!(
            CoreCLR.work_elapsed_ns(
                &json!({"work_start_qpc":42,"work_end_qpc":45,"helper_frequency":10_000_000})
            ),
            Some(300)
        );
    }

    #[test]
    fn missing_reversed_and_unrepresentable_clocks_do_not_invent_elapsed_time() {
        assert_eq!(Node.work_elapsed_ns(&json!({"workEndNs":"1"})), None);
        assert_eq!(
            Node.work_elapsed_ns(&json!({"workStartNs":"2","workEndNs":"1"})),
            None
        );
        assert_eq!(
            Go.work_elapsed_ns(&json!({"work_start_ns":null,"work_end_ns":null})),
            None
        );
        for (start, end, frequency) in [(1, 0, 10_000_000), (0, 1, 0), (0, i64::MAX, 1)] {
            assert_eq!(
                CoreCLR.work_elapsed_ns(
                    &json!({"work_start_qpc":start,"work_end_qpc":end,"helper_frequency":frequency})
                ),
                None
            );
        }
    }
}
