use hunin_core::{
    knowledge::{Store, retrieval::Access},
    project::{Project, ProjectBinding},
    records::{Clock, Record, RecordSchema, RecordTime, SourceDefinition, SourceHandle},
};
use serde_json::{Value, json};
use std::cell::Cell;

// avoid spending a 50 ms summary deadline contending with the other
// sqlite stress fixtures running in the same integration-test process.
static TIMED_READ: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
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
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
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
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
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

fn contribute(s: &Store, entries: Value) -> Value {
    s.write(
        &s.project().binding(),
        &Project::new_id().unwrap(),
        json!({"entries":entries}),
    )
    .unwrap()
}

fn entry(receipt: &Value, slot: usize) -> Value {
    json!({"kind":"entry","id":receipt["entries"][slot]["id"],"view":receipt["revision"]})
}

#[test]
fn independent_reader_finds_an_orphan_and_a_late_withdrawal_without_reindexing() {
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "orphan").unwrap();
    let binding = project.binding();
    let s = Store::new(project);
    let body = json!({"text":"not the hot path","basis":"hypothesis","requires":[]});
    let selector = json!({"kind":"operation","key":"refresh"});
    let receipt = contribute(
        &s,
        json!([{"version":1,"kind":"claim","body":body,"selectors":[selector]}]),
    );
    let citation = entry(&receipt, 0);
    drop(s);
    let s = Store::new(Project::open_read_only(dir.path(), &binding).unwrap());
    let grant = Grant::default();
    let reader = s.reader([1; 32], &grant);
    let found = reader.search(&json!({})).unwrap();
    assert_eq!(found["items"][0]["ref"], citation);
    assert_eq!(found["items"][0]["selectors"][0], selector);
    assert_eq!(reader.open(&citation).unwrap()["original"]["body"], body);
    let writer = Store::new(Project::open_bound(dir.path(), &binding).unwrap());
    sync(&writer);
    let withdrawal = contribute(
        &writer,
        json!([{"version":1,"kind":"claim","body":body,"withdrawn":true,"replaces":[citation],"revision_reason":"counterexample"}]),
    );
    let q = json!({"selector":selector});
    let found = reader.search(&q).unwrap();
    assert_eq!(found["search"], "partial");
    assert_eq!(found["items"][0]["status"], "withdrawn");
    assert_eq!(
        reader.open(&citation).unwrap()["at_citation"]["status"],
        "current"
    );
    assert_eq!(reader.open(&citation).unwrap()["status"], "withdrawn");
    let limited = Grant {
        deny: withdrawal["entries"][0]["id"].clone(),
        ..Grant::default()
    };
    assert!(s.reader([1; 32], &limited).search(&q).is_err());
    sync(&writer);
    let found = reader.search(&q).unwrap();
    assert_eq!(found["search"], "complete");
    assert_eq!(found["items"][0]["status"], "withdrawn");
}

#[test]
fn effective_labels_and_shared_slices_are_not_collapsed() {
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
    let (_dir, s, source) = setup();
    source.append(&[record(0, 0)]).unwrap();
    let view = s.project().revision().unwrap();
    let r = json!({"kind":"record","run":"run","source":"source","id":"event-0000","view":view});
    let selector = json!({"kind":"test","key":"case"});
    let label = json!({"version":1,"kind":"association","body":{"relation":"labels"},"selectors":[selector],"links":[{"role":"on","ref":r}]});
    let receipt = contribute(&s, json!([label]));
    let selection = json!({"version":1,"kind":"selection","body":{"method":"count","version":1,"inputs":[{"source":{"kind":"source","run":"run","id":"source","view":view},"run":{"kind":"run","id":"run","view":view},"cutoff":view,"spec":{"schema":"counter","version":1,"where":{"count":0}}}],"result":{"coverage":"complete","value":1}}});
    s.publish(
        &s.project().binding(),
        &Project::new_id().unwrap(),
        json!({"entries":[selection,selection]}),
    )
    .unwrap();
    sync(&s);
    let grant = Grant::default();
    let reader = s.reader([1; 32], &grant);
    let q = json!({"selector":selector});
    let found = reader.search(&q).unwrap();
    assert_eq!(found["items"][0]["kind"], "selection", "{found}");
    assert_eq!(found["items"][1]["kind"], "selection", "{found}");
    assert_eq!(found["items"][2]["kind"], "record", "{found}");
    assert_eq!(found["items"][2]["related"].as_array().unwrap().len(), 3);
    let mut change = label;
    change["selectors"][0]["key"] = json!("renamed");
    change["replaces"] = json!([entry(&receipt, 0)]);
    change["revision_reason"] = json!("renamed");
    contribute(&s, json!([change]));
    let old = reader.search(&q).unwrap();
    assert_eq!(old["items"].as_array().unwrap().len(), 1);
    assert_eq!(old["items"][0]["status"], "superseded");
    sync(&s);
    assert_eq!(
        reader.search(&q).unwrap()["items"][0]["status"],
        "superseded"
    );
}

#[test]
fn resume_and_refresh_are_pinned_and_only_refresh_includes_late_deliveries() {
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
    let (_dir, s, source) = setup();
    let receipt = contribute(
        &s,
        json!([
            {"version":1,"kind":"question","body":{"text":"how many?","state":"open"},"investigation":"task"},
            {"version":1,"kind":"decision","body":{"text":"measure","state":"proposed","requires":[]},"investigation":"task"}
        ]),
    );
    let grant = Grant::default();
    let reader = s.reader([5; 32], &grant);
    let q = json!({"investigation":"task","view":receipt["revision"]});
    let before = reader.resume(&q).unwrap();
    assert_eq!(
        before["effects"]["items"][0]["state"], "unclaimed",
        "{before}"
    );
    assert_eq!(before["disposition"]["items"][0]["state"], "proposed");
    assert_eq!(before["questions"]["items"][0]["state"], "open");
    let batch: Vec<_> = (0..100).map(|n| record(n, n as i64)).collect();
    source.append(&batch).unwrap();
    let mut refresh = json!({"investigation":"task","since":receipt["revision"]});
    let first = reader.refresh(&refresh).unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 64);
    assert_eq!(first["items"][0]["ref"]["id"], "event-0000");
    source.append(&[record(100, 1)]).unwrap();
    assert_eq!(reader.resume(&q).unwrap(), before);
    refresh["continuation"] = first["continuation"].clone();
    let second = reader.refresh(&refresh).unwrap();
    assert_eq!(second["items"].as_array().unwrap().len(), 36);
    assert_eq!(second["items"][35]["ref"]["id"], "event-0099");
    let section=reader.resume(&json!({"investigation":"task","section":"evidence","view":q["view"],"continuation":before["evidence"]["browse"]})).unwrap();
    assert_eq!(section["items"].as_array().unwrap().len(), 1);
    assert!(
        reader
            .refresh(&json!({"investigation":"task","since":0}))
            .is_err()
    );
}

#[test]
#[ignore = "large project acceptance, inserts and indexes one million records"]
fn million_unrelated_records_do_not_require_a_read_side_scan() {
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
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
fn failed_without_records_stays_visible_beside_older_measurements() {
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
    use hunin_core::control::{Action, Controller, RequestId};
    let (_dir, s, source) = setup();
    source.append(&[record(1, 10)]).unwrap();
    sync(&s);
    let p = s.project();
    let inquiry = p
        .create_investigation("failure", "failed attempt", json!({}))
        .unwrap();
    let run = p
        .create_run(
            &inquiry,
            "failed",
            json!({"selectors":[query()["selector"]]}),
        )
        .unwrap();
    let owner = Controller::new(p.clone());
    let key = RequestId {
        project: p.id().into(),
        caller: "test".into(),
        id: "bad".into(),
    };
    owner.accept(&key, &run, Action::Launch, json!({})).unwrap();
    let launch = owner.dispatch(&key).unwrap();
    let grant = Grant::default();
    let reader = s.reader([0; 32], &grant);
    let pending = reader.resume(&json!({"investigation":"failure"})).unwrap();
    assert_eq!(pending["effects"]["items"][0]["state"], "dispatched");
    owner
        .complete(
            &key,
            launch.generation,
            false,
            json!({"error":"unavailable","cleanup_pending":true}),
        )
        .unwrap();
    let diff = reader
        .refresh(&json!({"investigation":"failure","since":pending["view"]}))
        .unwrap();
    assert_eq!(diff["items"][0]["state"], "failed");
    sync(&s);
    let both = reader.search(&query()).unwrap();
    assert_eq!(both["items"][0]["kind"], "record");
    assert_eq!(both["items"][1]["failed"], true, "{both}");
    assert_eq!(both["items"][1]["pending"], true, "{both}");
    let catalog = reader
        .search(&json!({"scope":"investigations","selector":query()["selector"]}))
        .unwrap();
    assert_eq!(catalog["items"].as_array().unwrap().len(), 2, "{catalog}");
    let one = reader
        .search(&json!({"selector":query()["selector"],"investigation":"failure"}))
        .unwrap();
    assert_eq!(one["items"].as_array().unwrap().len(), 1);
    assert_eq!(one["items"][0]["failed"], true);
}

#[test]
fn foreign_binding_and_access_changes_are_checked_before_delivery() {
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
    let (_dir, s, source) = setup();
    source.append(&[record(1, 10)]).unwrap();
    sync(&s);
    let (_other, t, _) = setup();
    let grant = Grant::default();
    let reader = s.reader([1; 32], &grant);
    let page = reader.search(&query()).unwrap();
    let mut q = query();
    q["continuation"] = page["browse"].clone();
    assert!(t.reader([1; 32], &grant).search(&q).is_err());
    assert!(
        reader
            .open(&json!({"kind":"run","id":"run","project":t.project().binding()}))
            .is_err()
    );
    struct Revoked(Cell<u64>);
    impl Access for Revoked {
        fn generation(&self, _: &ProjectBinding) -> Option<u64> {
            self.0.set(self.0.get() + 1);
            Some(self.0.get())
        }
        fn permits(&self, _: &Value) -> bool {
            true
        }
    }
    assert!(
        s.reader([1; 32], &Revoked(Cell::new(0)))
            .search(&query())
            .is_err()
    );
}

#[test]
fn hints_require_one_matched_checked_observation_and_never_start_work() {
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
    use hunin_core::knowledge::retrieval::CalculationBudget;
    struct Matched;
    impl Access for Matched {
        fn generation(&self, _: &ProjectBinding) -> Option<u64> {
            Some(0)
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
        ) -> hunin_core::project::Result<Value> {
            Ok(json!({"state":"matched","verified":true}))
        }
    }
    let (_dir, s, _) = setup();
    let q = json!({"selector":{"kind":"metric","key":"encodes"},"use":"frequency","target":{"point":"target"}});
    let selection = json!({"version":1,"kind":"selection","selectors":[q["selector"]],"body":{
        "method":"value","view":s.project().revision().unwrap(),"version":1,
        "inputs":[{"run":{"kind":"run","id":"run","view":s.project().revision().unwrap()}}],
        "meaning":{"quantity":"encodes","unit":"count","denominator":"one preview"},
        "result":{"coverage":"complete","value":0},"checks":[{"scope":"pixels","outcome":"passed"}]}});
    let publish = || {
        s.publish(
            &s.project().binding(),
            &Project::new_id().unwrap(),
            json!({"entries":[selection]}),
        )
        .unwrap()
    };
    publish();
    let reader = s.reader([7; 32], &Matched);
    let mut seen = Default::default();
    assert!(reader.hint(&q, &mut seen).is_none());
    sync(&s);
    let before = s.project().revision().unwrap();
    let hint = reader.hint(&q, &mut seen).unwrap();
    assert_eq!(hint["value"], 0);
    assert!(hint.to_string().len() <= 1024);
    assert!(reader.hint(&q, &mut seen).is_none());
    assert_eq!(s.project().revision().unwrap(), before);
    assert!(
        s.reader([7; 32], &Grant::default())
            .hint(&q, &mut Default::default())
            .is_none()
    );
    publish();
    sync(&s);
    assert!(reader.hint(&q, &mut Default::default()).is_none());
}

#[test]
fn compact_summary_restarts_browse_and_rejected_candidates_advance() {
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
    let (_dir, s, source) = setup();
    let grant = Grant::default();
    let reader = s.reader([1; 32], &grant);
    let entries:Vec<_>=(0..4).map(|_|json!({"version":1,"kind":"note","selectors":[query()["selector"]],"body":{"text":"detail".repeat(650)}})).collect();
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
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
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
fn active_capability_catalog_respects_replacements_without_relabeling_runs() {
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
    let (_dir, s, _) = setup();
    let p = s.project();
    let post = |body: Value| {
        let receipt = s
            .publish(
                &p.binding(),
                &Project::new_id().unwrap(),
                json!({"entries":[{"version":1,"kind":"capability","body":body}]}),
            )
            .unwrap();
        entry(&receipt, 0)
    };
    let grant = Grant::default();
    let reader = s.reader([0; 32], &grant);
    let original = post(
        json!({"action":"register","previous":null,"definition":{"key":"build","operation":"cold"}}),
    );
    let catalog = json!({"scope":"capabilities"});
    assert_eq!(
        reader.search(&catalog).unwrap()["items"][0]["ref"]["id"],
        original["id"]
    );
    let i = p
        .create_investigation("build-test", "targets", json!({}))
        .unwrap();
    p.create_run(&i, "old-build", json!({"capability":original}))
        .unwrap();
    sync(&s);
    let by_old = json!({"selector":{"kind":"operation","key":"cold"}});
    let current = post(
        json!({"action":"register","previous":original,"definition":{"key":"build","operation":"warm"}}),
    );
    let stale = reader
        .search(&json!({"scope":"capabilities","selector":by_old["selector"]}))
        .unwrap();
    assert_eq!(stale["search"], "partial");
    assert!(stale["items"].as_array().unwrap().is_empty());
    assert_eq!(reader.open(&original).unwrap()["head"]["id"], current["id"]);
    sync(&s);
    let historical = reader.search(&by_old).unwrap();
    assert!(historical["items"].to_string().contains("old-build"));
    let now = reader
        .search(&json!({"selector":{"kind":"operation","key":"warm"}}))
        .unwrap();
    assert!(!now["items"].to_string().contains("old-build"));
    post(json!({"action":"retire","key":"build","previous":current}));
    assert_eq!(reader.search(&catalog).unwrap()["items"], json!([]));
    assert_eq!(
        reader.open(&original).unwrap()["at_citation"]["status"],
        "active"
    );
}

#[test]
fn read_grants_apply_to_transitive_premises_and_launch_definitions() {
    use hunin_core::control::{Action, Controller, RequestId};
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
    let (_dir, s, source) = setup();
    let receipt = contribute(
        &s,
        json!([
            {"kind":"note","version":1,"body":{"text":"restricted"},"investigation":"task"},
            {"kind":"claim","version":1,"body":{"text":"intermediate","basis":"interpretation","requires":[]},"links":[{"role":"supports","ref":{"kind":"local","slot":0}}]},
            {"kind":"claim","version":1,"body":{"text":"conclusion","basis":"interpretation","requires":[]},"selectors":[query()["selector"]],"links":[{"role":"supports","ref":{"kind":"local","slot":1}}]}
        ]),
    );
    let restricted = Grant {
        deny: receipt["entries"][0]["id"].clone(),
        ..Grant::default()
    };
    let reader = s.reader([1; 32], &restricted);
    sync(&s);
    assert!(reader.open(&entry(&receipt, 2)).is_err());
    assert!(reader.search(&query()).is_err());
    let c = Controller::new(s.project().clone());
    let key = RequestId {
        project: "project".into(),
        caller: "testing".into(),
        id: "request".into(),
    };
    c.accept(
        &key,
        &source.run(),
        Action::Launch,
        json!({"measurement":{"definition":entry(&receipt,0)}}),
    )
    .unwrap();
    assert!(
        reader
            .open(&json!({"kind":"request","caller":"testing","id":"request"}))
            .is_err()
    );
    assert!(reader.open(&json!({"kind":"run","id":"run"})).is_err());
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
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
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

#[test]
fn the_catalog_can_start_with_a_question_and_pick_up_an_existing_run_later() {
    let root = tempfile::tempdir().unwrap();
    let p = Project::create(root.path(), "project").unwrap();
    let s = Store::new(p.clone());
    let q = json!({"new_investigation":{"name":"export","metadata":{}},"entries":[{"version":1,"kind":"question","investigation":{"new":true},"body":{"state":"open","text":"is a preview required?"}}]});
    let first = s
        .write(&p.binding(), &Project::new_id().unwrap(), q)
        .unwrap();
    let home = &first["investigation"];
    let question = first["entries"][0]["id"].as_str().unwrap();
    let access = Grant::default();
    let ro = Store::new(Project::open_read_only(root.path(), &p.binding()).unwrap());
    let reader = ro.reader([7; 32], &access);
    let catalog = reader
        .search(&json!({"scope":"investigations","mode":"browse"}))
        .unwrap();
    assert_eq!(catalog["items"][0]["ref"]["id"], *home);
    let query = json!({"investigation":home,"section":"questions","mode":"browse"});
    let initial = reader.resume(&query).unwrap();
    assert_eq!(initial["items"][0]["ref"]["id"], question);
    assert!(
        p.all_runs(Default::default(), None)
            .unwrap()
            .items
            .is_empty()
    );
    let other = p
        .create_investigation("other", "export", json!({}))
        .unwrap();
    let run = p.create_run(&other, "earlier", json!({})).unwrap();
    let attachment = json!({"version":1,"kind":"association","investigation":home,"body":{"relation":"includes"},"links":[{"role":"on","ref":{"kind":"run","id":run.id,"view":p.revision().unwrap()}}]});
    s.write(
        &p.binding(),
        &Project::new_id().unwrap(),
        json!({"entries":[attachment]}),
    )
    .unwrap();
    let after = reader.resume(&query).unwrap();
    assert_eq!(after["items"][0]["ref"]["id"], question);
    let evidence = reader
        .resume(&json!({"investigation":home,"section":"evidence","mode":"browse"}))
        .unwrap();
    assert!(evidence.to_string().contains("earlier"), "{evidence}");
    assert_eq!(
        s.resolve(&json!({"kind":"run","id":run.id,"view":p.revision().unwrap()}))
            .unwrap()["investigation"],
        "other"
    );
}

#[test]
fn suggestions_keep_spelling_filters_and_scope_without_resolving_them() {
    let _guard = TIMED_READ.lock().unwrap_or_else(|e| e.into_inner());
    let (_dir, s, source) = setup();
    let mut row = record(0, 0);
    row.function = Some("cache_retention".into());
    source.append(&[row]).unwrap();
    let access = Grant::default();
    let reader = s.reader([7; 32], &access);
    let mut q =
        json!({"selector":{"kind":"symbol","key":"cache_retentoin"},"run":"run","match":"fuzzy"});
    assert_eq!(reader.search(&q).unwrap()["search"], "partial");
    sync(&s);
    let suggestions = reader.search(&q).unwrap();
    let hit = &suggestions["items"][0];
    assert_eq!(hit["selector"]["key"], "cache_retention", "{suggestions}");
    assert_eq!(hit["score"], 1);
    assert_eq!(hit["next"]["arguments"]["filters"]["run"], "run");
    assert_eq!(hit["next"]["arguments"]["match"], "exact");
    assert!(hit.get("ref").is_none());
    q["match"] = json!("exact");
    assert_eq!(reader.search(&q).unwrap()["items"], json!([]));
    q["match"] = json!("text");
    q["selector"]["key"] = json!("retention CACHE");
    assert_eq!(
        reader.search(&q).unwrap()["items"][0]["selector"]["key"],
        "cache_retention"
    );
    q["selector"]["key"] = json!("retent");
    assert_eq!(reader.search(&q).unwrap()["items"], json!([]));
    q["selector"]["kind"] = json!("artifact");
    assert!(reader.search(&q).is_err());
}

#[test]
fn run_details_and_export_keep_the_cleanup_state_at_the_cited_view() {
    use hunin_core::control::{Action, Controller, RequestId};
    let (_dir, store, _source) = setup();
    let project = store.project();
    let owner = Controller::new(project.clone());
    let key = RequestId {
        project: project.id().into(),
        caller: "test".into(),
        id: "interrupted".into(),
    };
    owner
        .accept(&key, &project.reference("run"), Action::Launch, json!({}))
        .unwrap();
    owner.dispatch(&key).unwrap();
    let grant = Grant::default();
    let reader = store.reader([0; 32], &grant);
    let run = json!({"kind":"run","id":"run"});
    assert!(reader.open(&run).unwrap()["effects"][0]["cleanup_pending"].is_null());

    owner.interrupted(&key).unwrap();
    let pending = json!({"kind":"run","id":"run","view":project.revision().unwrap()});
    let resume = reader.resume(&json!({"investigation":"task"})).unwrap();
    assert_eq!(resume["effects"]["items"][0]["cleanup_pending"], true);
    owner
        .reconcile(&key, json!({"process":"absent"}), true)
        .unwrap();
    let settled = json!({"kind":"run","id":"run","view":project.revision().unwrap()});
    assert_eq!(
        reader.open(&pending).unwrap()["effects"][0]["cleanup_pending"],
        true
    );
    assert_eq!(
        reader.open(&run).unwrap()["effects"][0]["cleanup_pending"],
        false
    );
    let exported = reader
        .export(&project.binding(), &[pending, settled])
        .unwrap();
    assert_eq!(exported["items"][0]["effects"][0]["cleanup_pending"], true);
    assert_eq!(exported["items"][1]["effects"][0]["cleanup_pending"], false);
}

#[test]
fn record_open_and_export_share_the_exact_inline_byte_boundary() {
    let (_dir, store, source) = setup();
    let mut rows = [record(1, 1), record(2, 2)];
    for (offset, row) in rows.iter_mut().enumerate() {
        row.payload["padding"] = json!("");
        let length = 32 * 1024 + offset - serde_json::to_vec(row).unwrap().len();
        row.payload["padding"] = json!("x".repeat(length));
    }
    let view = source.append(&rows).unwrap().revision;
    let grant = Grant::default();
    let reader = store.reader([0; 32], &grant);
    let binding = store.project().binding();
    let citation =
        |id: &str| json!({"kind":"record","run":"run","source":"source","id":id,"view":view});
    let inline = citation(&rows[0].id);
    let deferred = citation(&rows[1].id);
    assert_eq!(reader.open(&inline).unwrap()["original"], json!(rows[0]));
    assert_eq!(
        reader.export(&binding, &[inline]).unwrap()["items"][0]["original"],
        json!(rows[0])
    );
    let opened = reader.open(&deferred).unwrap();
    assert_eq!(opened["original"]["value_ref"]["bytes"], 32769);
    assert!(matches!(
        reader.export(&binding, &[deferred]),
        Err(hunin_core::project::Error::Limit(_))
    ));
}
