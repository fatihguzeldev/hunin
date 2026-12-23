use anyhow::{Result, ensure};
use serde_json::Value;

// Retain exactly the bytes consumed, including undecodable and truncated records.
// Reopening the producer's path at exit could pick up a different file.
pub(crate) struct Delivery {
    pub original: Vec<u8>,
    expected: u64,
    finished: u64,
}

impl Delivery {
    pub fn new(offer: &Value) -> Option<Self> {
        Some(Self {
            original: vec![],
            expected: offer["gpu"]["passes"].as_u64()?,
            finished: 0,
        })
    }

    pub fn event(&mut self, row: &Value) -> Result<()> {
        ensure!(self.finished < self.expected, "GPU work after last pass");
        if let Some(pass) = row.get("pass") {
            ensure!(pass == self.finished, "unexpected GPU pass order");
        }
        if row["name"] == "gpu_pass_end" && row["kind"] == "event" {
            ensure!(
                row["pass"] == self.finished && row["complete"] == true,
                "incomplete GPU pass"
            );
            self.finished += 1;
        }
        Ok(())
    }

    pub fn complete(&self) -> bool {
        self.finished == self.expected
    }
}
