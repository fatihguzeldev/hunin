use super::{Grant, contribute, entry, query, record, setup, sync, timed_read};
use hunin_core::knowledge::Store;
use hunin_core::project::Project;
use serde_json::json;

#[test]
fn independent_reader_finds_an_orphan_and_a_late_withdrawal_without_reindexing() {
    let _guard = timed_read();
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
fn resume_and_refresh_are_pinned_and_only_refresh_includes_late_deliveries() {
    let _guard = timed_read();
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
    let section = reader
        .resume(&json!({
            "investigation": "task",
            "section": "evidence",
            "view": q["view"],
            "continuation": before["evidence"]["browse"]
        }))
        .unwrap();
    assert_eq!(section["items"].as_array().unwrap().len(), 1);
    assert!(
        reader
            .refresh(&json!({"investigation":"task","since":0}))
            .is_err()
    );
}

#[test]
fn failed_without_records_stays_visible_beside_older_measurements() {
    let _guard = timed_read();
    use hunin_core::control::{Controller, RunIntent};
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
    let key = owner
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Launch {
                run: run.clone(),
                arguments: json!({}),
            },
        )
        .unwrap()
        .outcome
        .request;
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
fn the_catalog_can_start_with_a_question_and_pick_up_an_existing_run_later() {
    let root = tempfile::tempdir().unwrap();
    let p = Project::create(root.path(), "project").unwrap();
    let s = Store::new(p.clone());
    let q = json!({
        "new_investigation": {"name":"export","metadata":{}},
        "entries": [{"version":1,"kind":"question","investigation":{"new":true},"body":{"state":"open","text":"is a preview required?"}}]
    });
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
    let attachment = json!({
        "version": 1,
        "kind": "association",
        "investigation": home,
        "body": {"relation":"includes"},
        "links": [{"role":"on","ref":{"kind":"run","id":run.id,"view":p.revision().unwrap()}}]
    });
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
