//! Portable projections of exported managed-runtime recordings.
//! No profiler, executable, environment lookup or target access is required.
mod configuration;
pub use configuration::configuration;
mod cprofile;
pub use cprofile::cprofile;
mod eventpipe;
mod jfr;
mod metadata;
pub use eventpipe::eventpipe;
pub use jfr::jfr;
pub use metadata::metadata;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

const MAX_DEPTH: usize = 4096;

#[derive(Default)]
struct Rows {
    rows: Vec<Value>,
    bytes: usize,
}
impl Rows {
    fn push(&mut self, mut row: Value) -> Result<()> {
        let mut units = row
            .get("units")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for name in row.as_object().unwrap().keys() {
            for (suffix, unit) in [("_bytes", "bytes"), ("_ns", "ns")] {
                if name.ends_with(suffix) {
                    units.insert(name.clone(), Value::from(unit));
                }
            }
        }
        if !units.is_empty() {
            row["units"] = Value::Object(units);
        }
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
