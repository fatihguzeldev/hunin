//! Periodic wall-time snapshots. A blocked thread can occur in every round.
use super::{Observation, Probe, Runtime, as_string, write};
use crate::{Error, Extraction, Result, prepared::bounded_file, record};
use hunin_core::records::{FieldType, RecordSchema};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;

pub const SCOPE: &str = "wall snapshots in run(), including waiting threads. the sampler thread \
    requests a round every 10 ms. interpreter locks can delay or prevent sampling. \
    starting a thread can substantially slow PyPy even before the first sample. \
    snapshots measure neither CPU time nor call counts";

fn implementation(runtime: Runtime) -> Result<&'static str> {
    match runtime {
        Runtime::Python => Ok("cpython"),
        Runtime::Pypy => Ok("pypy"),
        Runtime::Ruby => Ok("ruby"),
        _ => Err(Error("wall sampling requires Python, PyPy or Ruby".into())),
    }
}

pub fn prepare(runtime: Runtime, executable: &Path, workload: &Path, area: &Path) -> Result<Probe> {
    let implementation = implementation(runtime)?;
    let mut probe = super::prepare(runtime, executable, workload, area)?;
    if runtime == Runtime::Ruby {
        write(
            &area.join("sample.rb"),
            include_str!("../../sdk/ruby/sample.rb"),
        )?;
    } else {
        write(
            &area.join("sample.py"),
            include_str!("../../sdk/python/sample.py"),
        )?;
    }
    probe.observation = Observation::Wall;
    probe.launch.environment.extend([
        ("HUNIN_STACK_SAMPLING".into(), "1".into()),
        ("HUNIN_STACK_RUNTIME".into(), implementation.into()),
        (
            "HUNIN_STACK_REPORT".into(),
            as_string(&area.join("stacks.json"))?,
        ),
    ]);
    Ok(probe)
}

pub(super) fn schema() -> RecordSchema {
    crate::schema(
        "wall.stack",
        SCOPE,
        &[
            (
                "count",
                FieldType::Unsigned,
                Some("observations"),
                "thread snapshots with this stack",
            ),
            (
                "frames",
                FieldType::Array,
                None,
                "leaf first, up to 32 frames, no locals",
            ),
        ],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Samples {
    runtime: String,
    ticks: u64,
    lost: u64,
    truncated: u64,
    stacks: Vec<Stack>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stack {
    count: u64,
    frames: Vec<Frame>,
}
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    function: String,
    file: String,
    line: u64,
}

pub(super) fn extract(
    path: &Path,
    runtime: Runtime,
    subject: &str,
    result: &mut Extraction,
) -> Result<()> {
    let bytes = bounded_file(path, result.limits.max_input_bytes.min(4 * 1024 * 1024))?;
    let samples: Samples =
        serde_json::from_slice(&bytes).map_err(|e| Error(format!("invalid wall profile: {e}")))?;
    if samples.runtime != implementation(runtime)? || samples.stacks.len() > 4096 {
        return Err(Error("wall profile runtime or stack limit mismatch".into()));
    }
    let mut observations = 0u64;
    for (i, stack) in samples.stacks.into_iter().enumerate() {
        if stack.count == 0
            || stack.frames.is_empty()
            || stack.frames.len() > 32
            || stack.frames.iter().any(|f| {
                f.line == 0
                    || !(1..=4096).contains(&f.file.len())
                    || !(1..=4096).contains(&f.function.len())
            })
        {
            return Err(Error("invalid wall stack".into()));
        }
        observations = observations
            .checked_add(stack.count)
            .ok_or_else(|| Error("wall count overflow".into()))?;
        let leaf = &stack.frames[0];
        let mut row = record(
            format!("wall-{i}"),
            "wall.stack",
            subject,
            json!({"count":stack.count,"frames":stack.frames}),
        );
        row.function = Some(leaf.function.clone());
        row.location = Some(format!("{}:{}", leaf.file, leaf.line));
        result.push(row)?;
    }
    if samples.truncated > observations || (samples.ticks == 0 && observations != 0) {
        return Err(Error("inconsistent wall profile counts".into()));
    }
    if samples.lost != 0 || samples.truncated != 0 {
        result.capture_complete = false;
        result.warnings.push(format!(
            "wall sampler lost {} observations or rounds and truncated {} stacks",
            samples.lost, samples.truncated
        ));
    }
    let summary = json!({"runtime":samples.runtime,"rounds":samples.ticks,"observations":observations,"lost":samples.lost,"truncated":samples.truncated});
    result.metadata["wall"] = summary;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Limits;

    fn decode(samples: serde_json::Value) -> Result<Extraction> {
        let area = tempfile::tempdir().unwrap();
        let path = area.path().join("stacks.json");
        std::fs::write(&path, samples.to_string()).unwrap();
        let mut data = Extraction::new(Limits::default(), json!({}));
        extract(&path, Runtime::Python, "probe", &mut data)?;
        Ok(data)
    }

    #[test]
    fn no_rounds_and_partial_observations_are_distinct() {
        let empty =
            decode(json!({"runtime":"cpython","ticks":0,"lost":0,"truncated":0,"stacks":[]}))
                .unwrap();
        assert!(empty.capture_complete);
        assert_eq!(empty.metadata["wall"]["observations"], 0);
        assert!(empty.records.is_empty());

        let partial = decode(json!({"runtime":"cpython","ticks":1,"lost":1,"truncated":1,
            "stacks":[{"count":2,"frames":[{"function":"fold","file":"a.py","line":2}]}]}))
        .unwrap();
        assert!(!partial.capture_complete);
        assert_eq!(partial.metadata["wall"]["observations"], 2);
        assert_eq!(partial.records[0].location.as_deref(), Some("a.py:2"));
        assert_eq!(partial.warnings.len(), 1);
    }

    #[test]
    fn reject_mismatched_or_impossible_wall_reports() {
        let frame = json!({"function":"fold","file":"a.py","line":2});
        let samples = json!({"runtime":"cpython","ticks":1,"lost":0,"truncated":0,
            "stacks":[{"count":1,"frames":[frame]}]});
        for (field, value) in [
            ("runtime", json!("pypy")),
            ("ticks", json!(0)),
            ("truncated", json!(2)),
        ] {
            let mut invalid = samples.clone();
            invalid[field] = value;
            assert!(decode(invalid).is_err());
        }
        for (field, value) in [
            ("count", json!(0)),
            ("frames", json!([])),
            ("frames", json!(vec![frame; 33])),
        ] {
            let mut invalid = samples.clone();
            invalid["stacks"][0][field] = value;
            assert!(decode(invalid).is_err());
        }
    }
}
