use crate::Error;
use hunin_core::records::{MAX_BATCH_BYTES, MAX_BATCH_RECORDS, Record, SourceHandle};
use std::time::Instant;

pub(crate) fn publish(
    source: &SourceHandle,
    records: &[Record],
    phase: &str,
    deadline: Instant,
) -> Result<usize, Error> {
    let mut start = 0;
    let mut encoded = Vec::new();
    let mut bytes = 0;
    let mut delivery = 0;
    for (index, record) in records.iter().enumerate() {
        if Instant::now() >= deadline {
            return Err(Error::Invalid(
                "source ingestion deadline exceeded; committed prefix remains durable",
            ));
        }
        encoded.clear();
        serde_json::to_writer(&mut encoded, record)?;
        let count = index - start;
        if count == MAX_BATCH_RECORDS
            || (count > 0 && encoded.len() > MAX_BATCH_BYTES.saturating_sub(bytes))
        {
            source.append_batch(&format!("{phase}-{delivery}"), &records[start..index])?;
            start = index;
            bytes = 0;
            delivery += 1;
        }
        bytes += encoded.len();
    }
    if start < records.len() {
        source.append_batch(&format!("{phase}-{delivery}"), &records[start..])?;
    }
    Ok(records.len())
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
    source.close(json!({})).unwrap();

    // After closure only a previously committed delivery with an identical body can replay.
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
