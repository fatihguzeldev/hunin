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
