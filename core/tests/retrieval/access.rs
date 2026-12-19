use super::{Grant, contribute, entry, query, record, setup, sync, timed_read};
use hunin_core::knowledge::retrieval::Access;
use hunin_core::project::ProjectBinding;
use serde_json::{Value, json};
use std::cell::Cell;

#[test]
fn foreign_binding_and_access_changes_are_checked_before_delivery() {
    let _guard = timed_read();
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
fn read_grants_apply_to_transitive_premises_and_launch_definitions() {
    use hunin_core::control::{Controller, RunIntent};
    use hunin_core::project::Project;
    let _guard = timed_read();
    let (_dir, s, source) = setup();
    let receipt = contribute(
        &s,
        json!([
            {"kind":"note","version":1,"body":{"text":"restricted"},"investigation":"task"},
            {
                "kind": "claim", "version": 1,
                "body": {"text": "intermediate", "basis": "interpretation", "requires": []},
                "links": [{"role": "supports", "ref": {"kind": "local", "slot": 0}}]
            },
            {
                "kind": "claim", "version": 1,
                "body": {"text": "conclusion", "basis": "interpretation", "requires": []},
                "selectors": [query()["selector"]],
                "links": [{"role": "supports", "ref": {"kind": "local", "slot": 1}}]
            }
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
    let registered = s.publish(&s.project().binding(), &Project::new_id().unwrap(),
        json!({"entries":[{"version":1,"kind":"capability","body":{"action":"register","previous":null,"definition":{"key":"preview","cases":{"fixed":{}}}}}]})).unwrap();
    let definition = entry(&registered, 0);
    let grant = Grant {
        deny: definition["id"].clone(),
        ..Grant::default()
    };
    let reader = s.reader([1; 32], &grant);
    let preparation = json!({"definition":definition,"case":"fixed","point":"preparation","facts":[],"missing":[]});
    let key = c.submit_known(&Project::new_id().unwrap(), RunIntent::Launch {
        run:source.run(),arguments:json!({"measurement":{"definition":definition,"case":"fixed","preparation":preparation}}),
    }).unwrap().outcome.request;
    let request = json!({"kind":"request","caller":key.caller,"id":key.id});
    assert!(s.reader([1; 32], &Grant::default()).open(&request).is_ok());
    assert!(reader.open(&request).is_err());
    assert!(reader.open(&json!({"kind":"run","id":"run"})).is_err());
}
