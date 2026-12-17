use hunin_app::knowledge::artifact::{Import, Retention, artifact_bytes, materialize};
use hunin_core::{
    knowledge::Store,
    project::{Error, Project},
};
use serde_json::{Value, json};

fn key() -> String {
    Project::new_id().unwrap()
}
fn entry(r: &Value) -> Value {
    json!({"kind":"entry","id":r["entries"][0]["id"],"view":r["revision"]})
}

#[test]
fn external_identity_is_not_a_fetch_and_replay_needs_no_file() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(Project::create(root.path(), "p").unwrap());
    let binding = store.project().binding();
    let bytes = b"\0raw\xff\r\n";
    let original = Import::new(
        bytes,
        "report",
        Retention::External {
            locator: "handle".into(),
        },
    );
    let id = key();
    let receipt = original
        .retain(&store, &binding, &id, || Ok(bytes))
        .unwrap();
    let external = entry(&receipt);
    assert!(artifact_bytes(&store, &external).is_err());
    let next = key();
    assert!(matches!(
        materialize(&store, &binding, &next, &external, |_| Ok(b"changed")),
        Err(Error::Conflict(_))
    ));
    assert_eq!(store.project().revision().unwrap(), 1);
    assert!(store.receipt(&next).unwrap().is_none());
    let retained = materialize(&store, &binding, &next, &external, |locator| {
        assert_eq!(locator, "handle");
        Ok(bytes)
    })
    .unwrap();
    drop(store);
    let store = Store::new(Project::open_bound(root.path(), &binding).unwrap());
    assert_eq!(
        original
            .retain(&store, &binding, &id, || panic!("reopened file"))
            .unwrap(),
        receipt
    );
    assert_eq!(
        materialize(&store, &binding, &next, &external, |_| panic!(
            "fetched locator"
        ))
        .unwrap(),
        retained
    );
    assert_eq!(artifact_bytes(&store, &entry(&retained)).unwrap(), bytes);
    assert_eq!(store.project().revision().unwrap(), 2);
}

#[test]
fn exact_decoded_lengths_ranges_format_and_original_size() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(Project::create(root.path(), "p").unwrap());
    let binding = store.project().binding();
    let bytes = vec![0xff; 40 * 1024 + 1];
    let save = |data: &[u8], fmt: &str, retention| {
        Import::new(data, fmt, retention).retain(&store, &binding, &key(), || Ok(data))
    };
    assert!(save(&bytes, "x", Retention::Retained).is_err());
    assert!(save(&[], "x", Retention::Retained).is_ok());
    assert!(save(&bytes[..40960], &"é".repeat(64), Retention::Retained).is_ok());
    assert!(save(&bytes[..40960], &"é".repeat(65), Retention::Retained).is_err());
    for range in [[0, 0], [2, 1], [0, 40961], [0, 40962]] {
        assert!(save(&bytes, "x", Retention::Excerpt { range }).is_err())
    }
    let receipt = save(&bytes, "x", Retention::Excerpt { range: [1, 40961] }).unwrap();
    let r = entry(&receipt);
    assert_eq!(artifact_bytes(&store, &r).unwrap(), &bytes[1..]);
    let b = &store.resolve(&r).unwrap()["body"];
    assert_eq!(b["original_length"], 40961);
    assert_ne!(b["sha256"], b["original_sha256"]);
    let bulk = vec![1; 16 * 1024 * 1024];
    let mut descriptor = Import::new(&bulk, "bulk", Retention::Excerpt { range: [0, 1] });
    descriptor
        .retain(&store, &binding, &key(), || Ok(&bulk))
        .unwrap();
    descriptor.length += 1;
    assert!(matches!(
        descriptor.retain(&store, &binding, &key(), || panic!("oversized input read")),
        Err(Error::Limit(_))
    ));
}
