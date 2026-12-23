//! Portable projections of exported managed-runtime recordings.
//! No profiler, executable, environment lookup or target access is required.
mod eventpipe;
mod jfr;
pub use eventpipe::eventpipe;
pub use jfr::jfr;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

const MAX_DEPTH: usize = 4096;

#[derive(Default)]
struct Rows {
    rows: Vec<Value>,
    bytes: usize,
}
impl Rows {
    fn push(&mut self, row: Value) -> Result<()> {
        ensure!(
            self.rows.len() < 500_000,
            "managed profile record limit exceeded"
        );
        self.bytes = self
            .bytes
            .checked_add(serde_json::to_vec(&row)?.len())
            .context("record size overflow")?;
        ensure!(
            self.bytes <= 128 * 1024 * 1024,
            "managed profile projection exceeds limit"
        );
        self.rows.push(row);
        Ok(())
    }
}
