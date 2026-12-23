use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::BTreeSet;

// Retain exactly the bytes consumed, including undecodable and truncated records.
// Reopening the producer's path at exit could pick up a different file.
pub(crate) struct Delivery {
    pub original: Vec<u8>,
    metal: bool,
    passes: Vec<BTreeSet<String>>,
    finished: usize,
    observed: usize,
}

impl Delivery {
    pub fn new(offer: &Value) -> Option<Self> {
        let groups = offer["gpu"]["metric_groups"].as_array()?;
        Some(Self {
            original: vec![],
            metal: offer["id"] == "metal.compute",
            passes: groups
                .iter()
                .map(|group| {
                    group
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|name| name.as_str().unwrap().to_owned())
                        .collect()
                })
                .collect(),
            finished: 0,
            observed: 0,
        })
    }

    pub fn event(&mut self, row: &Value) -> Result<()> {
        let remaining = self
            .passes
            .get_mut(self.finished)
            .context("GPU work after last pass")?;
        ensure!(row["pass"] == self.finished, "unexpected GPU pass order");
        if row["name"] == "gpu_pass_end" && row["kind"] == "event" {
            ensure!(
                row["complete"] == true
                    && self.observed > 0
                    && (self.metal || remaining.is_empty()),
                "missing GPU observations or requested metrics"
            );
            ensure!(
                row["checks"]["all_elements"] == true,
                "missing GPU output check"
            );
            self.finished += 1;
            self.observed = 0;
        } else if self.metal && row["name"] == "gpu_execution" {
            ensure!(
                remaining.contains(row["counter_set"].as_str().context("missing counter set")?)
                    && (row["complete"] == false
                        || row["raw_uint64_samples"]
                            .as_array()
                            .is_some_and(|v| !v.is_empty())),
                "missing Metal samples or unexpected counter set"
            );
            self.observed += 1;
        } else if !self.metal && row["kind"] == "gpu.metric" {
            ensure!(
                row["value"].is_number()
                    && row["valid"] != false
                    && row["lost"] != true
                    && remaining.remove(row["name"].as_str().context("missing metric name")?),
                "unexpected, duplicate or invalid CUDA metric"
            );
        } else if !self.metal && row["name"] == "cuda_interval" {
            self.observed += 1;
        }
        Ok(())
    }

    pub fn complete(&self) -> bool {
        self.finished == self.passes.len()
    }
}

#[test]
fn request_requires_matching_observations_and_checks() {
    use serde_json::json;
    let mut delivery =
        Delivery::new(&json!({"id":"cuda.events","gpu":{"metric_groups":[["x"]]}})).unwrap();
    let end = json!({"pass":0,"name":"gpu_pass_end","kind":"event","complete":true,"checks":{"all_elements":true}});
    assert!(delivery.event(&end).is_err());
    delivery
        .event(&json!({"pass":0,"name":"cuda_interval"}))
        .unwrap();
    assert!(delivery.event(&end).is_err());
    let mut metric = json!({"pass":0,"kind":"gpu.metric","name":"x","value":5});
    for (field, value) in [
        ("name", json!("y")),
        ("pass", json!(1)),
        ("valid", json!(false)),
        ("value", Value::Null),
    ] {
        let mut invalid = metric.clone();
        invalid[field] = value;
        assert!(delivery.event(&invalid).is_err());
    }
    delivery.event(&metric).unwrap();
    assert!(delivery.event(&metric).is_err());
    metric["pass"] = Value::Null;
    assert!(delivery.event(&metric).is_err());
    delivery.event(&end).unwrap();
    assert!(delivery.complete());
    assert!(delivery.event(&end).is_err());
}
