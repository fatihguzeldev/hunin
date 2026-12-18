use hunin_core::{
    control::{Controller, Investigation, NewRun, RunIntent, RunRequest, Submission},
    knowledge::{Store, parse},
    project::{Error, Project},
};
use serde_json::{Value, json};
use std::sync::Barrier;

fn key() -> String {
    Project::new_id().unwrap()
}
fn fresh() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(Project::create(root.path(), "project").unwrap());
    (root, store)
}
fn inquiry() -> Value {
    json!({"new_investigation":{"name":"export","metadata":{}},"entries":[
        {"version":1,"kind":"question","investigation":{"new":true},"body":{"text":"encode?","state":"open"}},
        {"version":1,"kind":"claim","investigation":{"new":true},"body":{"text":"only on save","basis":"hypothesis","requires":["consumer"]},"links":[{"role":"on","ref":{"kind":"local","slot":0}}]}
    ]})
}
fn reference(receipt: &Value, slot: usize) -> Value {
    json!({"kind":"entry","id":receipt["entries"][slot]["id"],"view":receipt["revision"]})
}
fn launch(p: &Project, id: &str) -> RunRequest {
    RunRequest {
        project: p.binding(),
        request_id: Some(id.into()),
        intent: RunIntent::Capture {
            run: NewRun {
                investigation: Investigation::New {
                    name: "export".into(),
                    metadata: json!({}),
                },
                label: Some("duplicate".into()),
                conditions: json!({}),
            },
            arguments: json!({}),
        },
    }
}

#[test]
fn one_request_namespace_across_two_writers() {
    let (root, store) = fresh();
    let p = store.project();
    let binding = p.binding();
    let peer = Controller::new(Project::open_bound(root.path(), &binding).unwrap());
    let id = key();
    let request = launch(p, &id);
    let gate = Barrier::new(2);
    let (receipt, control) = std::thread::scope(|scope| {
        let write = scope.spawn(|| {
            gate.wait();
            store.write(&binding, &id, inquiry())
        });
        gate.wait();
        let result = peer.submit(request.clone());
        (write.join().unwrap(), result)
    });
    assert_ne!(receipt.is_ok(), control.is_ok());
    assert_eq!(p.revision().unwrap(), 1);
    assert_eq!(store.receipt(&id).unwrap().is_some(), receipt.is_ok());
    if receipt.is_ok() {
        assert!(matches!(peer.submit(request), Err(Error::Conflict(_))));
    } else {
        assert!(matches!(
            store.write(&binding, &id, inquiry()),
            Err(Error::Conflict(_))
        ));
    }
    let db = rusqlite::Connection::open(p.directory().join("project.sqlite")).unwrap();
    let counts:(usize,usize,usize,usize)=db.query_row("SELECT (SELECT count(*) FROM investigations),(SELECT count(*) FROM runs),(SELECT count(*) FROM knowledge_entries),(SELECT count(*) FROM control_requests)",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert_eq!(
        counts,
        if receipt.is_ok() {
            (1, 0, 2, 0)
        } else {
            (1, 1, 0, 1)
        }
    );
    let (_other, foreign) = fresh();
    assert!(foreign.write(&binding, &id, inquiry()).is_err());
    assert!(foreign.receipt(&id).unwrap().is_none());
}

#[test]
fn local_slots_rollback_and_replay_after_restart() {
    let (root, store) = fresh();
    let binding = store.project().binding();
    let id = key();
    let (_other, foreign) = fresh();
    for bad in [
        json!({"kind":"local","slot":1}),
        json!({"kind":"entry","id":"missing","view":42}),
        json!({"kind":"entry","id":"x","view":0,"project":foreign.project().binding()}),
    ] {
        let mut batch = inquiry();
        batch["entries"][1]["links"][0]["ref"] = bad;
        assert!(store.write(&binding, &id, batch).is_err());
    }
    for (field, value) in [
        ("origin", json!("observed")),
        ("entry_id", json!("forged")),
        ("body", json!({"text":"check","passed":true})),
        (
            "replaces",
            json!([{"kind":"context","run":"r","id":"check","view":0}]),
        ),
        ("attributes", json!({"data":"a".repeat(1024*1024)})),
    ] {
        let mut batch = inquiry();
        batch["entries"][1][field] = value;
        assert!(store.write(&binding, &id, batch).is_err(), "{field}");
    }
    assert_eq!(store.project().revision().unwrap(), 0);
    assert_eq!(store.receipt(&id).unwrap(), None);
    let first = store.write(&binding, &id, inquiry()).unwrap();
    drop(store);
    let store = Store::new(Project::open_bound(root.path(), &binding).unwrap());
    let mut replay = inquiry();
    replay["entries"][0]["selectors"] = json!([]);
    replay["entries"][0]["body"] = parse(br#"{"state":"open","text":"encode?"}"#).unwrap();
    assert_eq!(store.write(&binding, &id, replay.clone()).unwrap(), first);
    replay["entries"].as_array_mut().unwrap().reverse();
    assert!(matches!(
        store.write(&binding, &id, replay),
        Err(Error::Conflict(_))
    ));
    let question = reference(&first, 0);
    let claim = store.resolve(&reference(&first, 1)).unwrap();
    assert_eq!(claim["links"][0]["ref"], question);
    assert_eq!(claim["origin"], "inferred");
    assert_eq!(
        store
            .receipts(
                first["investigation"].as_str(),
                question["id"].as_str(),
                None,
                1
            )
            .unwrap(),
        [first]
    );
    let empty = store
        .write(
            &binding,
            &key(),
            json!({"new_investigation":{"name":"empty","metadata":{}},"entries":[]}),
        )
        .unwrap();
    assert_eq!(store.receipts(None, None, None, 1).unwrap(), [empty]);
    let ro = Store::new(Project::open_read_only(root.path(), &binding).unwrap());
    assert!(ro.write(&binding, &key(), inquiry()).is_err());
    assert_eq!(ro.resolve(&question).unwrap()["body"]["text"], "encode?");
}

#[test]
fn branches_merge_only_the_current_frontier_and_allow_reopening() {
    let (root, store) = fresh();
    let binding = store.project().binding();
    let peer = Store::new(Project::open_bound(root.path(), &binding).unwrap());
    let start = store.write(&binding, &key(), inquiry()).unwrap();
    let initial = reference(&start, 1);
    let id = initial["id"].as_str().unwrap();
    let revise = |s: &Store, parents: Value, t: &str, withdraw: bool| {
        let mut entry = inquiry()["entries"][1].take();
        entry["investigation"] = start["investigation"].clone();
        entry["links"] = json!([]);
        entry["body"]["text"] = json!(t);
        entry["replaces"] = parents;
        entry["revision_reason"] = json!("different consumer");
        entry["withdrawn"] = json!(withdraw);
        s.write(&binding, &key(), json!({"entries":[entry]}))
            .map(|receipt| reference(&receipt, 0))
    };
    let (a, b) = std::thread::scope(|s| {
        let first = s.spawn(|| revise(&store, json!([initial]), "a", false).unwrap());
        let b = revise(&peer, json!([initial]), "b", false).unwrap();
        (first.join().unwrap(), b)
    });
    assert_eq!(store.leaves(id, 3).unwrap().len(), 2);
    let c = revise(&peer, json!([initial]), "c", false).unwrap();
    assert!(matches!(
        revise(&store, json!([a, b]), "d", false),
        Err(Error::Conflict(_))
    ));
    let merged = revise(&store, json!([a, b, c]), "merged", false).unwrap();
    assert_eq!(peer.leaves(id, 5).unwrap().len(), 1);
    assert!(revise(&store, json!([merged]), "altered", true).is_err());
    let withdrawn = revise(&store, json!([merged]), "merged", true).unwrap();
    assert_eq!(peer.leaves(id, 6).unwrap()[0]["withdrawn"], true);
    revise(&peer, json!([withdrawn]), "again", false).unwrap();
    assert_eq!(store.leaves(id, 7).unwrap()[0]["body"]["text"], "again");
    assert_eq!(
        store.leaves(id, 1).unwrap()[0],
        peer.resolve(&initial).unwrap()
    );
}

#[test]
fn strict_json_and_byte_limits() {
    for bytes in [
        &b"{\"a\":0,\"\\u0061\":1}"[..],
        b"18446744073709551616",
        b"-9223372036854775809",
        b"1e400",
        b"\"\xff\"",
        b"NaN",
    ] {
        assert!(parse(bytes).is_err())
    }
    assert_eq!(parse(b"-0.0").unwrap().to_string(), "0.0");
    assert_ne!(parse(b"1").unwrap(), parse(b"1.0").unwrap());
    for n in [32, 33] {
        let s = format!("{}0{}", "[".repeat(n), "]".repeat(n));
        assert_eq!(parse(s.as_bytes()).is_ok(), n == 32)
    }
    let (_root, s) = fresh();
    let binding = s.project().binding();
    for count in [32, 33] {
        let mut item = inquiry()["entries"][0].take();
        item["body"]["text"] = json!("é".repeat(2048));
        let list = vec![item; count];
        let mut batch = inquiry();
        batch["entries"] = json!(list);
        assert_eq!(s.write(&binding, &key(), batch).is_ok(), count == 32)
    }
    for (n, m, ok) in [(16, 512, true), (17, 512, false), (16, 513, false)] {
        let mut batch = inquiry();
        batch["entries"][0]["selectors"] = json!(
            (0..n)
                .map(|i| json!({"kind":"test","key":format!("{i:0m$}")}))
                .collect::<Vec<_>>()
        );
        assert_eq!(s.write(&binding, &key(), batch).is_ok(), ok);
    }
    let mut item = inquiry();
    item["entries"][1]["body"]["text"] = json!("é".repeat(2049));
    assert!(s.write(&binding, &key(), item).is_err());
}

#[test]
fn exact_control_history_and_keyed_reconciliation() {
    let (root, s) = fresh();
    let p = s.project();
    let binding = p.binding();
    let owner = Controller::new(Project::open_bound(root.path(), &binding).unwrap());
    let id = key();
    let Submission::Accepted(first) = owner.submit(launch(p, &id)).unwrap() else {
        panic!()
    };
    let request = first.outcome.request;
    let status = |v| {
        s.resolve(&json!({"kind":"request","id":id,"view":v}))
            .unwrap()
    };
    assert_eq!(status(1)["state"], "accepted");
    let generation = owner.dispatch(&request).unwrap().generation;
    drop(owner);
    let ro = Store::new(Project::open_read_only(root.path(), &binding).unwrap());
    assert_eq!(
        ro.launch(&first.outcome.run, 2).unwrap().unwrap()["state"],
        "dispatched"
    );
    assert_eq!(p.revision().unwrap(), 2);
    let peer = Controller::new(Project::open_bound(root.path(), &binding).unwrap());
    assert_eq!(status(3)["state"], "uncertain");
    let mut resolve = RunRequest {
        project: binding.clone(),
        request_id: Some(key()),
        intent: RunIntent::Reconcile {
            request: request.clone(),
            generation,
            view: 3,
            evidence: json!({"process":"absent","files":"removed"}),
            cleanup_complete: true,
        },
    };
    // A failed review must leave the key available for a corrected submission.
    for (expected, inspected) in [(generation, 2), (generation, 4), (generation + 1, 3)] {
        let mut stale = resolve.clone();
        let RunIntent::Reconcile {
            generation, view, ..
        } = &mut stale.intent
        else {
            unreachable!()
        };
        *generation = expected;
        *view = inspected;
        assert!(matches!(peer.submit(stale), Err(Error::Conflict(_))));
        assert_eq!(p.revision().unwrap(), 3);
        assert_eq!(status(3)["state"], "uncertain");
    }
    let Submission::Accepted(result) = peer.submit(resolve.clone()).unwrap() else {
        panic!()
    };
    assert_eq!(
        result.outcome.result.as_ref().unwrap()["cleanup_pending"],
        false
    );
    assert_eq!(status(4)["state"], "reconciled");
    assert_eq!(status(1)["state"], "accepted");
    assert_eq!(status(2)["state"], "dispatched");
    assert_eq!(status(3)["result"]["cleanup_pending"], true);
    let Submission::Accepted(replay) = peer.submit(resolve.clone()).unwrap() else {
        panic!()
    };
    assert!(!replay.newly_accepted);
    assert_eq!(replay.outcome.result, result.outcome.result);
    resolve.request_id = Some(key());
    assert!(matches!(peer.submit(resolve), Err(Error::Conflict(_))));
    assert!(
        peer.complete(&request, generation, true, json!({}))
            .is_err()
    );
    assert_eq!(p.revision().unwrap(), 4);
}

#[test]
fn publication_requires_the_home_and_every_cited_premise_under_one_generation() {
    use hunin_core::knowledge::{Permission, WriteAccess, retrieval::Access};
    use hunin_core::project::ProjectBinding;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };
    struct Grant {
        epoch: AtomicU64,
        hidden: Value,
    }
    impl Access for Grant {
        fn generation(&self, _: &ProjectBinding) -> Option<u64> {
            Some(self.epoch.load(Ordering::SeqCst))
        }
        fn permits(&self, item: &Value) -> bool {
            item["id"] != self.hidden
        }
    }
    impl WriteAccess for Grant {
        fn allows(&self, permission: Permission) -> bool {
            permission == Permission::Contribute
        }
    }
    let (_root, s) = fresh();
    let binding = s.project().binding();
    let original = key();
    let receipt = s.write(&binding, &original, inquiry()).unwrap();
    let grant = Arc::new(Grant {
        epoch: AtomicU64::new(0),
        hidden: receipt["entries"][0]["id"].clone(),
    });
    let restricted = Store::writer(s.project().clone(), grant.clone()).unwrap();
    let k = key();
    assert!(restricted.receipt(&original).is_err());
    assert!(restricted.write(&binding, &original, inquiry()).is_err());
    assert!(restricted.maintain(false).is_err());
    assert!(restricted.write(&binding,&k,json!({"entries":[{"kind":"note","version":1,"body":{"text":"linked"},"links":[{"role":"on","ref":reference(&receipt,1)}]}]})).is_err());
    assert_eq!(s.project().revision().unwrap(), 1);
    assert!(
        restricted
            .prepare_write(&binding, &k, &json!({"action":"retain"}))
            .is_err()
    );
    restricted.write(&binding, &k, inquiry()).unwrap();
    grant.epoch.store(1, Ordering::SeqCst);
    assert!(restricted.write(&binding, &key(), inquiry()).is_err());
    assert!(restricted.receipt(&k).is_err());
    assert_eq!(s.project().revision().unwrap(), 2);
}

#[test]
fn write_limits_cover_expansion_and_all_outgoing_references() {
    let (_root, s) = fresh();
    let p = s.project();
    let b = p.binding();
    let mut refs = vec![];
    for n in 0..9 {
        let entries=(0..32).map(|i|json!({"version":1,"kind":"note","selectors":[{"kind":"subject","key":format!("seed-{n}-{i}")}],"body":{"text":"source"}})).collect::<Vec<_>>();
        let r = s.write(&b, &key(), json!({"entries":entries})).unwrap();
        refs.extend((0..32).map(|i| json!({"role":"on","ref":reference(&r,i)})));
    }
    for n in [256, 257] {
        let batch = json!({"entries":[{"version":1,"kind":"note","links":&refs[..n],"body":{"text":"large evidence set"}}]});
        assert_eq!(s.write(&b, &key(), batch).is_ok(), n == 256);
    }
    for n in [65536, 65537] {
        let requires: Vec<_> = (0..255).map(|i| format!("project.{i:0244}")).collect();
        let mut body = json!({"basis":"hypothesis","text":"a","requires":requires});
        body["text"] = json!("s".repeat(1 + n - body.to_string().len()));
        assert_eq!(body.to_string().len(), n);
        let batch = json!({"entries":[{"version":1,"kind":"claim","links":[refs[0]],"body":body}]});
        assert_eq!(s.write(&b, &key(), batch).is_ok(), n == 65536);
    }
    let bytes = 1024 * 1024;
    for n in [bytes, bytes + 1] {
        let intent = json!({"value":"x".repeat(n-12)});
        assert_eq!(intent.to_string().len(), n);
        assert_eq!(s.prepare_write(&b, &key(), &intent).is_ok(), n == bytes);
    }
    let mut batch = json!({"entries":[{"version":1,"kind":"note","links":[refs[0]],"body":{"text":"size"},"attributes":{"value":""}}]});
    let mut expanded = batch.clone();
    let item = &mut expanded["entries"][0];
    item["selectors"] = json!([]);
    item["withdrawn"] = json!(false);
    item["replaces"] = json!([]);
    item["revision"] = json!(p.revision().unwrap() + 1);
    item["entry_id"] = json!(key());
    item["origin"] = json!("contributed");
    item["slot"] = json!(0);
    let padding = bytes - expanded.to_string().len();
    for n in [padding + 1, padding] {
        batch["entries"][0]["attributes"]["value"] = json!("a".repeat(n));
        let before = p.revision().unwrap();
        assert_eq!(s.write(&b, &key(), batch.clone()).is_ok(), n == padding);
        assert_eq!(p.revision().unwrap(), before + u64::from(n == padding));
    }
}

#[test]
fn execution_never_promotes_preflight_identity_or_declared_dependencies() {
    let (_root, store) = fresh();
    let project = store.project();
    let control = Controller::new(project.clone());
    let mut request = launch(project, &key());
    let RunIntent::Capture { arguments, .. } = &mut request.intent else {
        unreachable!()
    };
    let declared = json!({
        "key":"warmup", "basis":"declared", "value":"cold", "source":{"declaration":true}
    });
    let preparation = json!({
        "point":"preparation",
        "subject":{"kind":"operation","key":"export"},
        "facts":[
            declared,
            {"key":"build", "basis":"observed", "value":{"sha256":"a".repeat(64)},
             "source":{"method":"file-sha256/1","role":"build"}},
            {"key":"dependencies","basis":"declared","value":"all","source":{"declaration":true}}
        ],
        "missing":[]
    });
    *arguments = json!({"preparation":preparation});
    let Submission::Accepted(first) = control.submit(request.clone()).unwrap() else {
        panic!()
    };
    let run = first.outcome.run;
    let accepted = project.revision().unwrap();
    let id = first.outcome.request;
    let generation = control.dispatch(&id).unwrap().generation;
    control
        .complete(&id, generation, true, json!({"ok":true}))
        .unwrap();
    let completed = project.revision().unwrap();
    control.submit(request).unwrap();
    control
        .complete(&id, generation, true, json!({"ok":true}))
        .unwrap();
    assert_eq!(project.revision().unwrap(), completed);
    let before = store.snapshots(&run, accepted).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0]["body"]["facts"], preparation["facts"]);
    let after = store.snapshots(&run, completed).unwrap();
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], before[0]);
    assert!(
        after
            .iter()
            .all(|snapshot| snapshot["origin"] == "observed")
    );
    let execution = &after[1]["body"];
    assert_eq!(execution["run"]["view"], completed);
    assert_eq!(execution["point"], "execution");
    assert_eq!(execution["facts"], json!([declared]));
    assert_eq!(
        execution["missing"],
        json!([
            {"key":"build","reason":"unverified"},
            {"key":"dependencies","reason":"incomplete"}
        ])
    );
}

#[test]
fn publishing_a_target_snapshot_keeps_its_contributed_origin() {
    let (_root, store) = fresh();
    let project = store.project();
    let id = key();
    let batch = json!({"entries":[{
        "version":1, "kind":"snapshot",
        "body":{
            "point":"target",
            "subject":{"kind":"operation","key":"export"},
            "facts":[], "missing":[]
        }
    }]});
    assert!(matches!(
        store.write(&project.binding(), &id, batch.clone()),
        Err(Error::Invalid(_))
    ));
    assert!(store.receipt(&id).unwrap().is_none());
    let receipt = store.publish(&project.binding(), &id, batch).unwrap();
    let target = store.resolve(&reference(&receipt, 0)).unwrap();
    assert_eq!(target["origin"], "contributed");
    assert_eq!(target["body"]["point"], "target");
}

#[test]
fn receipt_paging_includes_the_last_writable_revision_exactly_once() {
    let (_root, store) = fresh();
    let project = store.project();
    let binding = project.binding();
    let first = store.write(&binding, &key(), inquiry()).unwrap();
    let db = rusqlite::Connection::open(project.directory().join("project.sqlite")).unwrap();
    db.execute("UPDATE project_info SET revision=?1", [i64::MAX - 1])
        .unwrap();
    drop(db);
    let id = key();
    let last = store.write(&binding, &id, inquiry()).unwrap();
    assert_eq!(last["revision"], i64::MAX);
    assert_eq!(store.write(&binding, &id, inquiry()).unwrap(), last);
    assert!(matches!(
        store.write(&binding, &key(), inquiry()),
        Err(Error::Limit(_))
    ));

    let page = store.receipts(None, None, None, 1).unwrap();
    assert_eq!(page, [last]);
    let next = store
        .receipts(None, None, page[0]["revision"].as_u64(), 1)
        .unwrap();
    assert_eq!(next, [first]);
    assert!(
        store
            .receipts(None, None, next[0]["revision"].as_u64(), 1)
            .unwrap()
            .is_empty()
    );
}
