use hunin_core::{
    knowledge::{Store, retrieval::Access},
    project::{Project, ProjectBinding},
    records::{Clock, Record, RecordSchema, RecordTime, SourceDefinition, SourceHandle},
};
use serde_json::{Value, json};
use std::cell::Cell;

#[derive(Default)]
struct Grant {
    generation: Cell<u64>,
    deny: Value,
}
impl Access for Grant {
    fn generation(&self, _: &ProjectBinding) -> Option<u64> {
        Some(self.generation.get())
    }
    fn permits(&self, value: &Value) -> bool {
        self.deny.is_null() || value["id"] != self.deny
    }
}

fn setup() -> (tempfile::TempDir, Store, SourceHandle) {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "project").unwrap();
    let i = p.create_investigation("task", "why?", json!({})).unwrap();
    let run = p.create_run(&i, "run", json!({})).unwrap();
    let source = p
        .register_source(
            &run,
            SourceDefinition {
                id: "source".into(),
                target: None,
                schemas: vec![RecordSchema {
                    name: "counter".into(),
                    version: 1,
                    description: "counts".into(),
                    fields: std::collections::BTreeMap::from([(
                        "count".into(),
                        hunin_core::records::FieldSchema {
                            kind: hunin_core::records::FieldType::Unsigned,
                            required: true,
                            unit: Some("events".into()),
                            meaning: "Total".into(),
                        },
                    )]),
                }],
                clocks: vec![Clock {
                    id: "clock".into(),
                    ticks_per_second: 1000,
                    description: "monotonic".into(),
                }],
                interpretation: "one sample".into(),
                metadata: json!({}),
            },
        )
        .unwrap();
    (dir, Store::new(p), source)
}

fn record(n: usize, start: i64) -> Record {
    Record {
        id: format!("event-{n:04}"),
        schema: "counter".into(),
        schema_version: 1,
        subject: "canvas".into(),
        time: Some(RecordTime {
            clock: "clock".into(),
            start,
            end: Some(start + 10),
            uncertainty: 2,
        }),
        function: Some("draw".into()),
        location: None,
        operation: Some("render".into()),
        payload: json!({"count":n}),
    }
}

fn sync(s: &Store) {
    let rev = s.project().revision().unwrap();
    while !s.maintain(false).unwrap().complete {}
    assert_eq!(rev, s.project().revision().unwrap());
}

fn query() -> Value {
    json!({"selector":{"kind":"symbol","key":"draw"}})
}

#[test]
fn publication_intervals_exact_keys_and_cold_fallback() {
    let (_dir, s, source) = setup();
    let access = Grant::default();
    let reader = s.reader([8; 32], &access);
    source.append(&[record(0, 100)]).unwrap();
    source.append(&[record(1, 10)]).unwrap();
    let mut q = query();
    assert_eq!(reader.search(&q).unwrap()["search"], "partial");
    q["run"] = json!("run");
    let cold = reader.search(&q).unwrap();
    assert_eq!(cold["items"][1]["payload"]["count"], 0, "{cold}");
    assert_eq!(cold["last_recorded"]["refs"][0]["id"], "event-0001");
    assert_eq!(cold["most_recently_observed"]["ref"]["id"], "event-0000");
    sync(&s);
    let warm = reader.search(&query()).unwrap();
    assert_eq!(warm["items"], cold["items"]);
    let opened = reader.open(&warm["items"][1]["ref"]).unwrap();
    assert_eq!(opened["original"]["payload"]["count"], 0);
    assert_eq!(
        opened["source"]["item"]["definition"]["schemas"][0]["name"],
        "counter"
    );
    source.append(&[record(2, 113)]).unwrap();
    sync(&s);
    let overlap = reader.search(&query()).unwrap();
    assert_eq!(
        overlap["most_recently_observed"]["reason"],
        "overlapping intervals"
    );
    q["selector"]["key"] = json!("Draw");
    assert_eq!(reader.search(&q).unwrap()["items"], json!([]));
    for bad in [
        json!({"run":"run"}),
        json!({"source":"source"}),
        json!({"scope":"other"}),
        json!({"extra":true}),
        json!({"selector":{"kind":"test","key":"\n"}}),
    ] {
        assert!(reader.search(&bad).is_err());
    }
}

#[test]
fn checkpoint_pages_ignore_interleaved_writes_and_reject_changed_grants() {
    let (_dir, s, source) = setup();
    let access = Grant::default();
    let reader = s.reader([8; 32], &access);
    source.append(&[record(999, 0)]).unwrap();
    sync(&s);
    let old = s.project().revision().unwrap();
    let rows: Vec<_> = (0..256).map(|n| record(n, n as i64)).collect();
    source.append(&rows).unwrap();
    let progress = s.maintain(false).unwrap();
    assert!(!progress.complete);
    assert_eq!(progress.cutoff, old);
    let partial = reader.search(&query()).unwrap();
    assert_eq!(partial["search"], "partial");
    assert_eq!(partial["items"].as_array().unwrap().len(), 1);
    sync(&s);
    let mut q = query();
    q["mode"] = json!("browse");
    let first = reader.search(&q).unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 64, "{first}");
    let mut ids = Vec::new();
    let mut page = first.clone();
    source.append(&[record(777, 0)]).unwrap();
    sync(&s);
    loop {
        ids.extend(
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x["ref"]["id"].clone()),
        );
        assert_eq!(page["view"], first["view"]);
        if page["more"] == "no" {
            break;
        }
        q["continuation"] = page["continuation"].clone();
        page = reader.search(&q).unwrap();
    }
    let mut expected: Vec<_> = rows.iter().map(|r| json!(r.id)).collect();
    expected.push(json!("event-0999"));
    assert_eq!(ids, expected);
    access.generation.set(1);
    assert!(reader.search(&q).is_err());
    access.generation.set(0);
    let mut altered = q.clone();
    altered["selector"]["key"] = json!("other");
    assert!(reader.search(&altered).is_err());
    altered = q.clone();
    altered["continuation"] = json!(format!("{}A", q["continuation"].as_str().unwrap()));
    assert!(reader.search(&altered).is_err());
    assert!(s.reader([6; 32], &access).search(&q).is_err());
    let progress = s.maintain(true).unwrap();
    assert!(!progress.complete);
    assert!(reader.search(&q).is_ok());
    sync(&s);
    assert!(reader.search(&q).is_err());
}

#[test]
fn oversized_record_is_a_bounded_value_read() {
    let (_dir, s, source) = setup();
    let mut row = record(0, 1);
    row.payload["long"] = json!("x".repeat(300_000));
    source.append(&[row]).unwrap();
    sync(&s);
    let grant = Grant::default();
    let reader = s.reader([0; 32], &grant);
    let item = reader.search(&query()).unwrap();
    let opened = reader.open(&item["items"][0]["ref"]).unwrap();
    let v = serde_json::from_value(opened["original"]["value_ref"].clone()).unwrap();
    s.project().read_value(&v, 0, 256).unwrap();
    assert!(item.to_string().len() <= 4096);
}
