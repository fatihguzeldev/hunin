use super::{Grant, contribute, entry, query, record, setup, sync, timed_read};
use hunin_core::project::Project;
use serde_json::json;

#[test]
fn oversized_record_is_a_bounded_value_read() {
    let _guard = timed_read();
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

#[test]
fn effective_labels_and_shared_slices_are_not_collapsed() {
    let _guard = timed_read();
    let (_dir, s, source) = setup();
    source.append(&[record(0, 0)]).unwrap();
    let view = s.project().revision().unwrap();
    let r = json!({"kind":"record","run":"run","source":"source","id":"event-0000","view":view});
    let selector = json!({"kind":"test","key":"case"});
    let label = json!({
        "version": 1,
        "kind": "association",
        "body": {"relation":"labels"},
        "selectors": [selector],
        "links": [{"role":"on","ref":r}]
    });
    let receipt = contribute(&s, json!([label]));
    let selection = json!({
        "version": 1,
        "kind": "selection",
        "body": {
            "method": "count",
            "version": 1,
            "inputs": [{
                "source": {"kind": "source", "run": "run", "id": "source", "view": view},
                "run": {"kind": "run", "id": "run", "view": view},
                "cutoff": view,
                "spec": {"schema": "counter", "version": 1, "where": {"count": 0}}
            }],
            "result": {"coverage": "complete", "value": 1}
        }
    });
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
fn run_details_and_export_keep_the_cleanup_state_at_the_cited_view() {
    use hunin_core::control::{Controller, RunIntent};
    let (_dir, store, _source) = setup();
    let project = store.project();
    let owner = Controller::new(project.clone());
    let key = owner
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Launch {
                run: project.reference("run"),
                arguments: json!({}),
            },
        )
        .unwrap()
        .outcome
        .request;
    let generation = owner.dispatch(&key).unwrap().generation;
    let grant = Grant::default();
    let reader = store.reader([0; 32], &grant);
    let run = json!({"kind":"run","id":"run"});
    assert!(reader.open(&run).unwrap()["effects"][0]["cleanup_pending"].is_null());

    owner.interrupted(&key).unwrap();
    owner
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Reconcile {
                request: key.clone(),
                generation,
                view: project.revision().unwrap(),
                evidence: json!({"process":"waiting"}),
                cleanup_complete: false,
            },
        )
        .unwrap();
    let pending = json!({"kind":"run","id":"run","view":project.revision().unwrap()});
    let resume = reader.resume(&json!({"investigation":"task"})).unwrap();
    assert_eq!(resume["effects"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(resume["effects"]["items"][0]["cleanup_pending"], true);
    owner
        .reconcile(&key, json!({"process":"absent"}), true)
        .unwrap();
    let settled = json!({"kind":"run","id":"run","view":project.revision().unwrap()});
    assert_eq!(
        reader.resume(&json!({"investigation":"task"})).unwrap()["effects"]["items"],
        json!([])
    );
    assert_eq!(
        reader.open(&run).unwrap()["effects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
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
