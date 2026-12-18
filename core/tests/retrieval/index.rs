use super::{Grant, query, record, setup, sync, timed_read};
use hunin_core::knowledge::Store;
use hunin_core::project::Project;
use serde_json::json;

#[test]
fn publication_intervals_exact_keys_and_cold_fallback() {
    let _guard = timed_read();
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
#[ignore = "large project acceptance, inserts and indexes one million records"]
fn million_unrelated_records_do_not_require_a_read_side_scan() {
    let _guard = timed_read();
    let (dir, s, source) = setup();
    source.append(&[record(0, 0)]).unwrap();
    let db = rusqlite::Connection::open(s.project().directory().join("project.sqlite")).unwrap();
    // seed independent publication batches directly so the stress test measures
    // projection and reads, without the cost of a million producer calls.
    db.execute_batch(
        "
    BEGIN;
    WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<1000000),
    data AS (SELECT n,json_object('id','other-'||n,'schema','counter','schema_version',1,
        'subject','background','payload',json_object('count',n)) body FROM ids)
    INSERT INTO records(run,source,id,schema_name,schema_version,subject,body,body_bytes,revision)
    SELECT 'run','source','other-'||n,'counter',1,'background',body,length(body),
        (SELECT revision FROM project_info)+1+(n-1)/256 FROM data;
    UPDATE project_info SET revision=revision+3907;
    COMMIT;",
    )
    .unwrap();
    sync(&s);
    let binding = s.project().binding();
    drop(source);
    drop(s);
    let version = || {
        db.query_row("PRAGMA data_version", [], |r| r.get::<_, u64>(0))
            .unwrap()
    };
    let before = version();
    let read = Store::new(Project::open_read_only(dir.path(), &binding).unwrap());
    let grant = Grant::default();
    let reader = read.reader([1; 32], &grant);
    let result = reader.search(&query()).unwrap();
    if result["search"] == "partial" {
        assert!(
            result["reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("deadline"))
        );
    } else {
        assert_eq!(result["items"][0]["ref"]["id"], "event-0000");
    }
    assert!(reader.hint(&query(), &mut Default::default()).is_none());
    assert_eq!(version(), before);
}

#[test]
fn a_host_indexer_wakes_for_commits_from_reopened_execution_owners() {
    let _guard = timed_read();
    let (root, store, _source) = setup();
    let store = store.with_indexer().unwrap();
    let owner = store
        .reopen(Project::open_bound(root.path(), &store.project().binding()).unwrap())
        .unwrap();
    let run = owner.project().reference("run");
    let source = owner.project().source(&run, "source").unwrap();
    let access = Grant::default();
    let reader = store.reader([5; 32], &access);
    for id in 0..2 {
        source.append(&[record(id, 10 * id as i64)]).unwrap();
        let view = owner.project().revision().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let result = reader.search(&query()).unwrap();
            if result["cutoff"] == view && result["search"] == "complete" {
                assert_eq!(result["items"].as_array().unwrap().len(), id + 1);
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{result}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(store.project().revision().unwrap(), view);
    }
}

#[test]
fn losing_the_projection_preserves_citations_and_retires_cursors() {
    let _guard = timed_read();
    let (_root, s, source) = setup();
    source.append(&[record(0, 1)]).unwrap();
    sync(&s);
    let access = Grant::default();
    let reader = s.reader([5; 32], &access);
    let before = reader.search(&query()).unwrap();
    let view = s.project().revision().unwrap();
    let db = rusqlite::Connection::open(s.project().directory().join("project.sqlite")).unwrap();
    for table in ["search_postings", "search_state"] {
        let mut next = query();
        next["continuation"] = reader.search(&query()).unwrap()["browse"].clone();
        db.execute_batch(&format!("DROP TABLE {table}")).unwrap();
        let reference = &before["items"][0]["ref"];
        assert_eq!(
            reader.open(reference).unwrap()["original"]["payload"]["count"],
            0
        );
        assert_eq!(reader.search(&query()).unwrap()["search"], "partial");
        assert!(reader.search(&next).is_err());
        sync(&s);
        assert!(reader.search(&next).is_err());
        assert_eq!(reader.search(&query()).unwrap()["items"], before["items"]);
        assert_eq!(s.project().revision().unwrap(), view);
    }
}
