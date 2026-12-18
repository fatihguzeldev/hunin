use crate::Error;
use hunin_core::records::{Record, SourceHandle};
use std::time::Instant;

pub(crate) fn publish(
    source: &SourceHandle,
    records: &[Record],
    phase: &str,
    deadline: Instant,
) -> Result<usize, Error> {
    let mut batch = Vec::new();
    let mut bytes = 0;
    let mut delivery = 0;
    for record in records {
        if Instant::now() >= deadline {
            return Err(Error::Invalid(
                "source ingestion deadline exceeded; committed prefix remains durable",
            ));
        }
        let size = serde_json::to_vec(record)?.len();
        if !batch.is_empty() && (batch.len() == 256 || bytes + size > 4 * 1024 * 1024) {
            source.append_batch(&format!("{phase}-{delivery}"), &batch)?;
            batch.clear();
            bytes = 0;
            delivery += 1;
        }
        batch.push(record.clone());
        bytes += size;
    }
    if !batch.is_empty() {
        source.append_batch(&format!("{phase}-{delivery}"), &batch)?;
    }
    Ok(records.len())
}
