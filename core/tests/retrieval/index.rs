use super::{Grant, query, record, setup, sync, timed_read};
use hunin_core::knowledge::{Indexer, Store};
use hunin_core::project::Project;
use serde_json::json;
use std::time::{Duration, Instant};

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
    db.execute_batch(include_str!("seed_records.sql")).unwrap();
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

fn observe_index(store: &Store) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        store.project().directory().join("project.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

fn cutoff(db: &rusqlite::Connection) -> u64 {
    db.query_row("SELECT cutoff FROM search_state", [], |row| row.get(0))
        .unwrap()
}

fn lock_writer(store: &Store) -> rusqlite::Connection {
    let lock =
        rusqlite::Connection::open(store.project().directory().join("project.sqlite")).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    lock
}

#[test]
fn a_locked_last_publication_recovers_without_a_later_commit() {
    let (_root, store, source) = setup();
    sync(&store);
    let db = observe_index(&store);
    let before = cutoff(&db);
    let view = source.close(json!({})).unwrap();
    assert!(view > before);
    let lock = lock_writer(&store);
    let writer = store.with_indexer().unwrap();
    std::thread::sleep(Duration::from_millis(2350));
    assert_eq!(cutoff(&db), before);
    drop(lock);
    let end = Instant::now() + Duration::from_secs(4);
    while cutoff(&db) < view {
        assert!(Instant::now() < end, "missed the final publication");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(writer.project().revision().unwrap(), view);
}

#[test]
fn an_exhausted_worker_reports_contention_then_a_writer_resumes_durable_lag() {
    let (root, store, source) = setup();
    let view = source.close(json!({})).unwrap();
    let lock = lock_writer(&store);
    let indexer = Indexer::new(store.project()).unwrap();
    drop(indexer.attach(store.project().clone()).unwrap());
    let end = Instant::now() + Duration::from_secs(8);
    while indexer.failure().is_none() {
        assert!(Instant::now() < end, "contention was not reported");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(indexer.failure(), Some("index writer busy"));
    drop(indexer);
    drop(lock);
    let db = observe_index(&store);
    assert_eq!(cutoff(&db), 0);
    let writer = Project::open_bound(root.path(), &store.project().binding()).unwrap();
    drop(Store::new(writer).with_indexer().unwrap());
    assert_eq!(cutoff(&db), view);
    assert_eq!(store.project().revision().unwrap(), view);
}

#[test]
fn a_lock_held_by_the_last_publisher_does_not_block_shutdown() {
    let (_root, store, source) = setup();
    source.close(json!({})).unwrap();
    let lock = lock_writer(&store);
    let writer = store.with_indexer().unwrap();
    let start = Instant::now();
    drop(writer);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(cutoff(&lock), 0);
}

#[test]
fn a_host_indexer_wakes_for_commits_from_reopened_execution_owners() {
    let (root, store, _source) = setup();
    let store = store.with_indexer().unwrap();
    let owner = store
        .reopen(Project::open_bound(root.path(), &store.project().binding()).unwrap())
        .unwrap();
    let run = owner.project().reference("run");
    let source = owner.project().source(&run, "source").unwrap();
    let access = Grant::default();
    let reader = store.reader([5; 32], &access);
    let db = observe_index(&store);
    let mut browse = query();
    browse["mode"] = json!("browse");
    for id in 0..2 {
        source.append(&[record(id, 10 * id as i64)]).unwrap();
        let view = owner.project().revision().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while cutoff(&db) < view {
            assert!(std::time::Instant::now() < deadline, "index behind {view}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let result = reader.search(&browse).unwrap();
        assert_eq!(result["cutoff"], view, "{result}");
        assert_eq!(result["search"], "complete", "{result}");
        assert_eq!(result["items"].as_array().unwrap().len(), id + 1);
        assert_eq!(result["items"][0]["ref"]["id"], format!("event-{id:04}"));
        assert_eq!(store.project().revision().unwrap(), view);
    }
}

#[test]
fn the_last_publisher_drains_queued_work_past_an_incomplete_pass() {
    let (root, store, source) = setup();
    for batch in 0..3 {
        let rows: Vec<_> = (batch * 256..(batch + 1) * 256)
            .map(|n| record(n, n as i64))
            .collect();
        source.append(&rows).unwrap();
    }
    assert!(!store.maintain(false).unwrap().complete);
    let db = observe_index(&store);
    let store = store.with_indexer().unwrap();
    let owner = store
        .reopen(Project::open_bound(root.path(), &store.project().binding()).unwrap())
        .unwrap();
    let run = owner.project().reference("run");
    let publisher = owner.project().source(&run, "source").unwrap();
    drop(owner);
    drop(store);
    for id in 768..778 {
        publisher.append(&[record(id, id as i64)]).unwrap();
    }
    let view = publisher.close(json!({})).unwrap();
    drop(publisher);

    assert_eq!(cutoff(&db), view);
    let count: usize = db
        .query_row(
            "SELECT count(*) FROM search_postings JOIN search_state USING (generation)
         WHERE tag='symbol' AND key='draw' AND revision <= cutoff",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 778);
}

#[test]
fn an_idle_indexer_does_not_build_or_pin_a_store_and_rejects_its_replacement() {
    let (root, store, source) = setup();
    let view = source.close(json!({})).unwrap();
    drop(source);
    let db = observe_index(&store);
    let indexer = Indexer::new(store.project()).unwrap();
    let reader = Project::open_read_only(root.path(), indexer.binding()).unwrap();
    drop(indexer.attach(reader).unwrap());
    drop(store);
    assert_eq!(cutoff(&db), 0);
    drop(db);
    Project::retire(root.path(), indexer.binding(), view).unwrap();
    let replacement = Project::create(root.path(), "project").unwrap();
    assert!(matches!(
        indexer.attach(replacement),
        Err(hunin_core::project::Error::ForeignProject)
    ));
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
