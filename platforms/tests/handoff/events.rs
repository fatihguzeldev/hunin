use hunin_core::records::{
    Clock, FieldSchema, FieldType, Record, RecordSchema, RecordTime, SourceDefinition, SourceHandle,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

pub(super) fn instrumentation(parent: u32, child: u32) -> SourceDefinition {
    let fields = BTreeMap::from([
        (
            "pid".into(),
            FieldSchema {
                kind: FieldType::Unsigned,
                required: true,
                unit: None,
                meaning: "actual fixture process id, separately bound to its stable core target"
                    .into(),
            },
        ),
        (
            "value".into(),
            FieldSchema {
                kind: FieldType::Unsigned,
                required: true,
                unit: Some("checksum".into()),
                meaning: "deterministic result from the executed worker".into(),
            },
        ),
        (
            "parent".into(),
            FieldSchema {
                kind: FieldType::Nullable(Box::new(FieldType::String)),
                required: true,
                unit: None,
                meaning: "explicit received causal token's logical parent; null remains unlinked"
                    .into(),
            },
        ),
        (
            "token".into(),
            FieldSchema {
                kind: FieldType::Nullable(Box::new(FieldType::String)),
                required: true,
                unit: None,
                meaning: "token actually transferred over a channel or process stdin".into(),
            },
        ),
    ]);
    SourceDefinition {
        id: "instrumentation".into(),
        target: None,
        schemas: vec![RecordSchema {
            name: "native.handoff.event".into(),
            version: 1,
            fields,
            description: "fixture-origin instrumentation with explicit tokens and process-local intervals".into(),
        }],
        clocks: [parent, child].into_iter().map(|pid| Clock {
            id: format!("fixture-instant-{pid}"),
            ticks_per_second: 1_000_000_000,
            description: "std Instant from this process's fixture startup; separate process clocks have no measured alignment".into(),
        }).collect(),
        interpretation: "native-handoff-fixture/1".into(),
        metadata: json!({
            "origin": "instrumented",
            "clock_uncertainty_ns": 1000000,
            "relationship_basis": "received token, never overlapping time intervals",
            "input": "fixed wrapping integer recurrence, seeds1/2/3, fifty million iterations"
        }),
    }
}

pub(super) fn ingest_events(
    source: &SourceHandle,
    path: &Path,
    parent: u32,
    child: u32,
    seen: &mut BTreeMap<String, Record>,
) {
    let text = std::fs::read_to_string(path).unwrap();
    assert!(text.len() < 65536);
    for value in completed_events(&text) {
        let id = value["id"].as_str().unwrap().to_string();
        if seen.contains_key(&id) {
            continue;
        }
        let pid = value["pid"].as_u64().unwrap() as u32;
        assert!([parent, child].contains(&pid));
        let record = Record {
            id: id.clone(),
            schema: "native.handoff.event".into(),
            schema_version: 1,
            subject: if pid == parent { "parent" } else { "child" }.into(),
            operation: Some(id.clone()),
            function: None,
            location: None,
            time: Some(RecordTime {
                clock: format!("fixture-instant-{pid}"),
                start: value["start_ns"].as_i64().unwrap(),
                end: Some(value["end_ns"].as_i64().unwrap()),
                uncertainty: 1_000_000,
            }),
            payload: value,
        };
        source.append(std::slice::from_ref(&record)).unwrap();
        seen.insert(id, record);
    }
}

pub(super) fn expected(mut n: u64) -> u64 {
    for i in 0..50_000_000 {
        n = n
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407)
            ^ i;
    }
    n
}

fn completed_events(text: &str) -> impl Iterator<Item = Value> + '_ {
    text.split_inclusive('\n')
        .filter_map(|line| line.strip_suffix('\n'))
        .map(|line| serde_json::from_str(line).unwrap())
}

#[test]
fn live_reads_wait_for_the_journal_newline() {
    let journal = "{\"id\":1}\n{\"id\":2}\n";
    for split in 0..=journal.len() {
        let mut events = completed_events(&journal[..split]);
        if split >= journal.len() / 2 {
            assert_eq!(events.next(), Some(json!({"id": 1})));
        }
        if split == journal.len() {
            assert_eq!(events.next(), Some(json!({"id": 2})));
        }
        assert_eq!(events.next(), None);
    }
}
