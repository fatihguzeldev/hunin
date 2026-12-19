use crate::Error;
use hunin_core::records::{MAX_BATCH_BYTES, MAX_BATCH_RECORDS, Record, SourceHandle};
use std::time::Instant;

use hunin_core::records::Spool;
use std::sync::atomic::{AtomicBool, Ordering};

struct Delivery<'a> {
    source: &'a SourceHandle,
    phase: &'a str,
    index: usize,
    batch: Vec<Record>,
    bytes: usize,
    total: usize,
}
impl<'a> Delivery<'a> {
    fn new(source: &'a SourceHandle, phase: &'a str) -> Self {
        Self {
            source,
            phase,
            index: 0,
            batch: Vec::with_capacity(MAX_BATCH_RECORDS),
            bytes: 0,
            total: 0,
        }
    }
    fn push(&mut self, row: Record, size: usize) -> Result<(), Error> {
        if self.batch.len() == MAX_BATCH_RECORDS
            || size > MAX_BATCH_BYTES.saturating_sub(self.bytes)
        {
            self.flush()?;
        }
        self.batch.push(row);
        self.bytes += size;
        Ok(())
    }
    fn flush(&mut self) -> Result<(), Error> {
        if !self.batch.is_empty() {
            if self.index > 0 && self.index.is_multiple_of(64) {
                crate::capacity::check_space(self.source.project().directory())?;
            }
            self.source
                .append_batch(&format!("{}-{}", self.phase, self.index), &self.batch)?;
            self.total += self.batch.len();
            self.batch.clear();
            self.index += 1;
            self.bytes = 0;
        }
        Ok(())
    }
}

pub(crate) fn publish(
    source: &SourceHandle,
    records: &[Record],
    phase: &str,
    deadline: Instant,
) -> Result<usize, Error> {
    let mut d = Delivery::new(source, phase);
    for r in records {
        if Instant::now() >= deadline {
            return Err(Error::Invalid(
                "source ingestion deadline exceeded; committed prefix remains durable",
            ));
        }
        d.push(r.clone(), r.encoded_len()?)?;
    }
    d.flush()?;
    Ok(d.total)
}

pub(crate) fn publish_spool(
    source: &SourceHandle,
    spool: &mut Spool,
    tail: &[Record],
    phase: &str,
    stop: Option<&AtomicBool>,
) -> Result<usize, Error> {
    ingest(source, Some(spool), tail, phase, stop)
}

// row and byte boundaries are independent of file reads and spill thresholds.
pub(super) fn ingest(
    source: &SourceHandle,
    spool: Option<&mut Spool>,
    tail: &[Record],
    phase: &str,
    stop: Option<&AtomicBool>,
) -> Result<usize, Error> {
    let check = || {
        if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
            Err(Error::Invalid("owner cancelled measurement"))
        } else {
            Ok(())
        }
    };
    let mut d = Delivery::new(source, phase);
    if let Some(file) = spool {
        file.try_visit(|r, n| {
            check()?;
            d.push(r, n)
        })?;
    }
    for r in tail {
        check()?;
        d.push(r.clone(), r.encoded_len()?)?;
    }
    check()?;
    d.flush()?;
    Ok(d.total)
}

#[test]
fn retry_reuses_the_same_row_and_byte_boundaries_after_a_failed_tail() {
    use hunin_core::{project::Project, records::SourceDefinition};
    use serde_json::json;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "delivery").unwrap();
    let investigation = project
        .create_investigation("i", "delivery", json!({}))
        .unwrap();
    let run = project.create_run(&investigation, "r", json!({})).unwrap();
    let source = project
        .register_source(
            &run,
            SourceDefinition {
                id: "events".into(),
                target: None,
                schemas: vec![hunin_runtimes::sdk::event_schema()],
                clocks: vec![],
                interpretation: "measurements".into(),
                metadata: json!({}),
            },
        )
        .unwrap();
    let mut rows: Vec<_> = (0..261)
        .map(|i| Record {
            id: i.to_string(),
            subject: "preview".into(),
            schema: "sdk.event".into(),
            schema_version: 1,
            time: None,
            function: None,
            location: None,
            operation: None,
            payload: json!({"name":"size","value":i,"kind":"measure","unit":"bytes"}),
        })
        .collect();
    for row in &mut rows[256..] {
        row.payload["extra"] = json!("x".repeat(900_000));
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    rows[260].schema = "missing".into();
    assert!(matches!(
        publish(&source, &rows, "work", deadline),
        Err(Error::Core(hunin_core::project::Error::Invalid(_)))
    ));
    let prefix = project.revision().unwrap();
    rows[260].schema = "sdk.event".into();
    assert_eq!(publish(&source, &rows, "work", deadline).unwrap(), 261);
    assert_eq!(project.revision().unwrap(), prefix + 1);
    let mut spool = Spool::new(dir.path()).unwrap();
    for row in &rows[..258] {
        spool.push(row).unwrap();
    }
    assert!(
        publish_spool(
            &source,
            &mut spool,
            &rows[258..],
            "work",
            Some(&AtomicBool::new(true))
        )
        .is_err()
    );
    assert_eq!(
        publish_spool(&source, &mut spool, &rows[258..], "work", None).unwrap(),
        261
    );
    assert_eq!(project.revision().unwrap(), prefix + 1);
    source.close(json!({})).unwrap();

    // after closure only a previously committed delivery with an identical body can replay.
    for (id, batch) in [
        ("work-0", &rows[..256]),
        ("work-1", &rows[256..260]),
        ("work-2", &rows[260..]),
    ] {
        assert_eq!(
            source.append_batch(id, batch).unwrap().replayed,
            batch.len()
        );
    }
}
