use hunin_core::{
    knowledge::{Store, retrieval::Access},
    project::{Error, Project, ProjectBinding},
    records::{FieldSchema, FieldType, Record, RecordSchema, SourceDefinition},
};
use serde_json::{Value, json};
use std::cell::Cell;

#[derive(Default)]
struct Grant {
    denied: Value,
    revoke_on: Value,
    generation: Cell<u64>,
}
impl Access for Grant {
    fn generation(&self, _: &ProjectBinding) -> Option<u64> {
        Some(self.generation.get())
    }
    fn permits(&self, item: &Value) -> bool {
        if !self.revoke_on.is_null() && item["id"] == self.revoke_on {
            self.generation.set(1);
        }
        self.denied.is_null() || item["id"] != self.denied
    }
}

fn fresh() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "project").unwrap();
    (dir, Store::new(project))
}

fn contribute(store: &Store, entry: Value) -> Value {
    let receipt = store
        .write(
            &store.project().binding(),
            &Project::new_id().unwrap(),
            json!({"entries":[entry]}),
        )
        .unwrap();
    json!({"kind":"entry","id":receipt["entries"][0]["id"],"view":receipt["revision"]})
}

#[test]
fn read_only_export_keeps_cited_and_current_status_and_rechecks_permission() {
    let (dir, store) = fresh();
    let binding = store.project().binding();
    let original = json!({"version":1,"kind":"claim","selectors":[{"kind":"operation","key":"encode"}],
        "body":{"text":"only on save","basis":"hypothesis","requires":[]}});
    let cited = contribute(&store, original.clone());
    let mut withdrawn = original.clone();
    withdrawn["replaces"] = json!([cited]);
    withdrawn["withdrawn"] = json!(true);
    withdrawn["revision_reason"] = json!("preview also encodes");
    let correction = contribute(&store, withdrawn);
    drop(store);
    let store = Store::new(Project::open_read_only(dir.path(), &binding).unwrap());
    let grant = Grant::default();
    let refs = [correction.clone(), cited.clone()];
    let result = store
        .reader([0; 32], &grant)
        .export(&binding, &refs)
        .unwrap();
    assert_eq!(result["version"], 1);
    assert_eq!(result["binding"], json!(binding));
    assert_eq!(result["view"], correction["view"]);
    assert_eq!(result["items"][0]["ref"], correction);
    let item = &result["items"][1];
    assert_eq!(item["ref"], cited);
    assert_eq!(item["original"]["body"], original["body"]);
    assert_eq!(item["original"]["origin"], "inferred");
    assert_eq!(item["at_citation"]["status"], "current");
    assert_eq!(item["status"], "withdrawn");
    assert_eq!(item["corrections"][0]["ref"], correction);
    assert_eq!(item["corrections"][0]["reason"], "preview also encodes");
    assert_eq!(store.project().revision().unwrap(), result["view"]);

    let limited = Grant {
        denied: correction["id"].clone(),
        ..Grant::default()
    };
    let err = store
        .reader([0; 32], &limited)
        .export(&binding, std::slice::from_ref(&cited))
        .unwrap_err();
    assert!(matches!(err, Error::Invalid(msg) if msg == "insufficient authorized scope"));
    let revoked = Grant {
        revoke_on: cited["id"].clone(),
        ..Grant::default()
    };
    assert!(
        store
            .reader([0; 32], &revoked)
            .export(&binding, &refs)
            .is_err()
    );
    assert_eq!(revoked.generation.get(), 1);
}

#[test]
fn requires_exact_bound_references_and_limits_the_whole_envelope() {
    let (_dir, store) = fresh();
    let (_other, foreign) = fresh();
    let binding = store.project().binding();
    let other = foreign.project().binding();
    let grant = Grant::default();
    let reader = store.reader([0; 32], &grant);
    let p = store.project();
    p.create_investigation("task", "why?", json!({})).unwrap();
    let citation = json!({"kind":"investigation","id":"task","view":p.revision().unwrap()});
    let small = vec![citation.clone(); 64];
    assert_eq!(
        reader.export(&binding, &small).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        64
    );
    assert!(matches!(
        reader.export(&other, &small),
        Err(Error::ForeignProject)
    ));
    let mut wrong = citation.clone();
    wrong["project"] = json!(other);
    assert!(matches!(
        reader.export(&binding, &[wrong]),
        Err(Error::ForeignProject)
    ));
    assert!(reader.export(&binding, &[]).is_err());
    assert!(matches!(
        reader.export(&binding, &vec![citation.clone(); 65]),
        Err(Error::Limit(_))
    ));
    for bad in [
        json!({"kind":"investigation","id":"task"}),
        json!({"kind":"investigation","id":"task","view":0}),
        json!({"kind":"investigation","id":"task","view":99}),
        json!({"kind":"investigation","id":"task","view":1,"extra":true}),
        json!({"kind":"investigation","id":"missing","view":1}),
    ] {
        assert!(reader.export(&binding, &[citation.clone(), bad]).is_err());
    }
    let large = contribute(
        &store,
        json!({"kind":"note","version":1,"investigation":"task","body":{"text":"é".repeat(2048)}}),
    );
    assert!(
        reader
            .export(&binding, std::slice::from_ref(&large))
            .is_ok()
    );
    assert!(matches!(
        reader.export(&binding, &vec![large; 16]),
        Err(Error::Limit(_))
    ));
}

#[test]
fn includes_the_original_record_and_source_or_refuses_the_selection() {
    let (_dir, store) = fresh();
    let p = store.project();
    let binding = p.binding();
    let home = p.create_investigation("task", "why?", json!({})).unwrap();
    let run = p.create_run(&home, "run", json!({})).unwrap();
    let source = p
        .register_source(
            &run,
            SourceDefinition {
                id: "source".into(),
                target: None,
                clocks: vec![],
                interpretation: "one frame".into(),
                metadata: json!({}),
                schemas: vec![RecordSchema {
                    name: "timing".into(),
                    version: 1,
                    description: "frame time".into(),
                    fields: [(
                        "elapsed".into(),
                        FieldSchema {
                            kind: FieldType::Unsigned,
                            required: true,
                            unit: Some("ms".into()),
                            meaning: "elapsed".into(),
                        },
                    )]
                    .into(),
                }],
            },
        )
        .unwrap();
    let row = Record {
        id: "frame".into(),
        subject: "canvas".into(),
        schema: "timing".into(),
        schema_version: 1,
        time: None,
        operation: None,
        location: None,
        function: None,
        payload: json!({"elapsed":13}),
    };
    let mut big = row.clone();
    big.id = "long".into();
    big.payload["padding"] = json!("x".repeat(40_000));
    let view = source.append(&[row.clone(), big]).unwrap().revision;
    let citation = json!({"kind":"record","run":"run","source":"source","id":"frame","view":view});
    let ready = json!({"kind":"source_event","run":"run","source":"source","id":"ready","event_kind":"ready","view":source.ready(json!({})).unwrap()});
    let event = json!({"kind":"source_event","run":"run","source":"source","id":"ready","event_kind":"gap","view":source.report_gap("ready",json!({"missed":3})).unwrap()});
    contribute(
        &store,
        json!({"kind":"note","version":1,"body":{"text":"missed three frames"},"links":[{"role":"on","ref":event}]}),
    );
    let grant = Grant::default();
    let reader = store.reader([0; 32], &grant);
    let result = reader
        .export(&binding, &[citation.clone(), event.clone()])
        .unwrap();
    let first = &result["items"][0];
    assert_eq!(first["original"], json!(row));
    assert_eq!(
        first["source"]["item"]["definition"]["schemas"][0]["fields"]["elapsed"]["unit"],
        "ms"
    );
    assert_eq!(result["items"][1]["original"]["missed"], 3);
    assert_eq!(result["items"][1]["related"][0]["kind"], "note");
    assert!(reader.open(&ready).unwrap().get("related").is_none());
    let limited = Grant {
        denied: json!("source"),
        ..Grant::default()
    };
    assert!(
        store
            .reader([0; 32], &limited)
            .export(&binding, &[event])
            .is_err()
    );
    let mut oversize = citation.clone();
    oversize["id"] = json!("long");
    assert!(matches!(
        reader.export(&binding, &[citation, oversize]),
        Err(Error::Limit(_))
    ));
    let definition = source.definition().unwrap();
    for i in 0..64 {
        p.register_source(
            &run,
            SourceDefinition {
                id: format!("additional-{i}"),
                ..definition.clone()
            },
        )
        .unwrap();
    }
    let many_sources = json!({"kind":"run","id":"run","view":p.revision().unwrap()});
    assert!(matches!(
        reader.export(&binding, &[many_sources]),
        Err(Error::Limit(_))
    ));
}

#[test]
fn same_request_id_from_another_caller_cannot_dispute_the_selected_request() {
    use hunin_core::control::{Action, Controller, RequestId};
    let (_dir, store) = fresh();
    let p = store.project();
    let home = p.create_investigation("task", "why?", json!({})).unwrap();
    let controller = Controller::new(p.clone());
    let request = |caller: &str| {
        let run = p.create_run(&home, caller, json!({})).unwrap();
        let key = RequestId {
            project: p.id().into(),
            caller: caller.into(),
            id: "request".into(),
        };
        controller
            .accept(&key, &run, Action::Launch, json!({}))
            .unwrap();
        json!({"kind":"request","caller":caller,"id":"request","view":p.revision().unwrap()})
    };
    let first = request("first");
    let second = request("second");
    contribute(
        &store,
        json!({"kind":"note","version":1,"body":{"text":"second launch used a different build"},"links":[{"role":"contradicts","ref":second}]}),
    );
    let grant = Grant::default();
    let reader = store.reader([0; 32], &grant);
    let answer = reader
        .export(&p.binding(), &[first.clone(), second.clone()])
        .unwrap();
    assert_eq!(answer["items"][0]["original"]["run_id"], "first");
    assert!(answer["items"][0].get("related").is_none(), "{answer}");
    assert_eq!(answer["items"][1]["disputed"], true);
    contribute(
        &store,
        json!({"kind":"note","version":1,"body":{"text":"the first build differs from the second"},
            "links":[{"role":"supports","ref":first},{"role":"contradicts","ref":second}]}),
    );
    let linked = reader.open(&first).unwrap();
    assert_eq!(linked["related"].as_array().unwrap().len(), 1);
    assert!(linked.get("disputed").is_none());
}
