use super::{Grant, contribute, query, record, setup, sync, timed_read};
use hunin_core::knowledge::retrieval::Access;
use hunin_core::project::ProjectBinding;
use serde_json::{Value, json};

#[test]
fn checkpoint_pages_ignore_interleaved_writes_and_reject_changed_grants() {
    let _guard = timed_read();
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
        assert!(ids.len() <= rows.len() + 1, "browse repeated records");
        assert!(page["continuation"].is_string());
        assert_ne!(page["continuation"], q["continuation"]);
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
fn compact_summary_restarts_browse_and_rejected_candidates_advance() {
    let _guard = timed_read();
    let (_dir, s, source) = setup();
    let grant = Grant::default();
    let reader = s.reader([1; 32], &grant);
    let entries: Vec<_> = (0..4)
        .map(|_| {
            json!({
                "version": 1,
                "kind": "note",
                "selectors": [query()["selector"]],
                "body": {"text":"detail".repeat(650)}
            })
        })
        .collect();
    contribute(&s, json!(entries));
    sync(&s);
    let summary = reader.search(&query()).unwrap();
    assert!(summary.to_string().len() <= 4096);
    assert_eq!(summary["items"].as_array().unwrap().len(), 3);
    let mut q = query();
    q["continuation"] = summary["browse"].clone();
    let page = reader.search(&q).unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 4);
    assert_eq!(page["items"][0]["ref"], summary["items"][0]["ref"]);
    let batch: Vec<_> = (0..256).map(|i| record(i, 0)).collect();
    source.append(&batch).unwrap();
    let mut q = json!({"mode":"browse","run":"run","selector":{"kind":"symbol","key":"absent"}});
    let rejected = reader.search(&q).unwrap();
    assert_eq!(rejected["items"], json!([]));
    assert!(rejected["continuation"].is_string());
    q["continuation"] = rejected["continuation"].clone();
    let end = reader.search(&q).unwrap();
    assert_eq!(end["items"], json!([]));
    assert_eq!(end["more"], "no");
}

#[test]
fn pre_cancelled_reads_do_no_maintenance() {
    let _guard = timed_read();
    struct Cancelled;
    impl Access for Cancelled {
        fn generation(&self, _: &ProjectBinding) -> Option<u64> {
            Some(1)
        }
        fn permits(&self, _: &Value) -> bool {
            true
        }
        fn cancellation(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
            Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                true,
            )))
        }
    }
    let (_dir, s, source) = setup();
    source.append(&[record(0, 0)]).unwrap();
    let reader = s.reader([0; 32], &Cancelled);
    assert!(matches!(
        reader.search(&query()),
        Err(hunin_core::project::Error::Interrupted(_))
    ));
    assert!(
        s.reader([0; 32], &Grant::default())
            .search(&query())
            .unwrap()["cutoff"]
            .is_null()
    );
}

#[test]
fn deadline_before_search_can_browse_the_original_view_and_still_checks_access() {
    let _guard = timed_read();
    use std::{cell::Cell, thread::sleep, time::Duration};
    struct SlowGrant(Cell<bool>, bool);
    impl Access for SlowGrant {
        fn generation(&self, _: &ProjectBinding) -> Option<u64> {
            if !self.0.replace(true) {
                sleep(Duration::from_millis(60));
            }
            Some(1)
        }
        fn permits(&self, value: &Value) -> bool {
            self.1 || value["kind"] != "symbol"
        }
    }

    let (_dir, s, source) = setup();
    source.append(&[record(0, 10)]).unwrap();
    sync(&s);
    let access = SlowGrant(Cell::new(false), true);
    let reader = s.reader([8; 32], &access);
    let view = s.project().revision().unwrap();
    let summary = reader.search(&query()).unwrap();
    assert_eq!(summary["search"], "partial", "{summary}");
    assert_eq!(summary["more"], "unknown");
    assert_eq!(summary["reasons"], json!(["deadline"]));
    assert_eq!(summary["view"], view);
    assert_eq!(summary["cutoff"], view);
    assert_eq!(summary["items"], json!([]));
    assert!(summary["browse"].is_string());
    assert!(summary.to_string().len() <= 4096);

    source.append(&[record(1, 20)]).unwrap();
    sync(&s);
    let mut q = query();
    q["continuation"] = summary["browse"].clone();
    let page = reader.search(&q).unwrap();
    assert_eq!(page["view"], view);
    assert_eq!(page["cutoff"], view);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["search"], "complete");

    let denied = SlowGrant(Cell::new(false), false);
    assert!(matches!(
        s.reader([8; 32], &denied).search(&query()),
        Err(hunin_core::project::Error::Invalid(_))
    ));
}

#[test]
fn interrupted_assessment_resumes_only_after_delivered_records() {
    let _guard = timed_read();
    use hunin_core::{
        knowledge::retrieval::CalculationBudget,
        project::{Error, Result},
    };
    use std::cell::Cell;
    struct StopAt(Cell<usize>);
    impl Access for StopAt {
        fn generation(&self, _: &ProjectBinding) -> Option<u64> {
            Some(1)
        }
        fn permits(&self, _: &Value) -> bool {
            true
        }
        fn evaluate(
            &self,
            _: &Value,
            _: &Value,
            _: &[&str],
            _: u64,
            _: &mut CalculationBudget,
        ) -> Result<Value> {
            if self.0.get() == 0 {
                return Err(Error::Limit("deadline".into()));
            }
            self.0.set(self.0.get() - 1);
            Ok(json!({"state":"unknown"}))
        }
    }

    let (_dir, s, source) = setup();
    source.append(&[record(0, 10), record(1, 20)]).unwrap();
    sync(&s);
    let access = StopAt(Cell::new(0));
    let reader = s.reader([1; 32], &access);
    let mut q = query();
    q["use"] = json!("cost");
    q["target"] = json!({});
    let summary = reader.search(&q).unwrap();
    assert_eq!(summary["more"], "unknown");
    assert_eq!(summary["reasons"], json!(["deadline"]));
    q["continuation"] = summary["browse"].clone();
    let stalled = reader.search(&q).unwrap();
    assert_eq!(stalled["search"], "partial");
    assert_eq!(stalled["more"], "unknown");
    assert!(stalled.get("continuation").is_none());
    assert_eq!(stalled["next"], "retry or refine search");

    access.0.set(1);
    let first = reader.search(&q).unwrap();
    assert_eq!(first["more"], "unknown");
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["items"][0]["ref"]["id"], "event-0000");
    q["continuation"] = first["continuation"].clone();
    access.0.set(1);
    let last = reader.search(&q).unwrap();
    assert_eq!(last["more"], "no");
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["items"][0]["ref"]["id"], "event-0001");

    // a spelling search advances by distinct keys, not by record.
    let mut row = record(2, 30);
    row.function = Some("draw_".into());
    source.append(&[row]).unwrap();
    sync(&s);
    for mode in ["fuzzy", "text"] {
        let mut q = json!({
            "selector":{"kind":"symbol","key":"draw"}, "mode":"browse",
            "match":mode,"use":"cost","target":{}
        });
        access.0.set(1);
        let first = reader.search(&q).unwrap();
        assert_eq!(first["reasons"], json!(["deadline"]), "{first}");
        assert_eq!(first["more"], "unknown");
        assert_eq!(first["items"][0]["selector"]["key"], "draw", "{first}");
        q["continuation"] = first["continuation"].clone();
        access.0.set(1);
        let last = reader.search(&q).unwrap();
        assert_eq!(last["items"][0]["selector"]["key"], "draw_", "{last}");
        assert_eq!(last["more"], "no");
    }
}
