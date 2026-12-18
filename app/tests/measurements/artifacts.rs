use super::*;

#[test]
fn one_pinned_artifact_can_be_decoded_without_running_a_workload() {
    use hunin_app::{
        knowledge::artifact::{Import, Retention},
        measurements::Decoder,
    };
    use hunin_core::records::{FieldSchema, FieldType, Record, RecordSchema};
    fn decode(bytes: &[u8]) -> hunin_core::project::Result<Vec<Record>> {
        let n: usize = serde_json::from_slice(bytes)?;
        Ok((0..n)
            .map(|i| Record {
                id: i.to_string(),
                schema: "frame".into(),
                schema_version: 1,
                subject: "export".into(),
                time: None,
                function: None,
                location: None,
                operation: None,
                payload: json!({"bytes":n,"ok":true}),
            })
            .collect())
    }
    fn scaled(bytes: &[u8]) -> hunin_core::project::Result<Vec<Record>> {
        let mut rows = decode(bytes)?;
        for row in &mut rows {
            row.payload["bytes"] = json!(1024);
        }
        Ok(rows)
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(Project::create(dir.path(), "reports").unwrap());
    let project = store.project().binding();
    let retain = |bytes: &[u8], retention| {
        reference(
            &Import::new(bytes, "frames", retention)
                .retain(&store, &project, &id(), || Ok(bytes))
                .unwrap(),
        )
    };
    let input = retain(b"[1]", Retention::Excerpt { range: [1, 2] });
    let mut history = vec![];
    let mut previous = Value::Null;
    for (version, expected) in [("1", 1), ("2", 1024)] {
        let mut m = manifest();
        let sha = digest(version.as_bytes());
        m["driver"] = json!({"kind":"import","name":"frame-report","version":version,"sha256":sha});
        m["variables"] = json!([]);
        m["quantities"] = json!({"bytes":{"population":"reported frames","boundary":"reported frame","source":"parsed","schema":"frame","version":1,"where":{},"field":"bytes","unit":"bytes","derive":"value"},
            "rows":{"population":"reported frames","boundary":"reported frame","source":"parsed","schema":"frame","version":1,"where":{},"unit":"count","derive":"count"}});
        m["checks"] = json!([{"scope":"historical output","mode":"output_equals","expected":null},
            {"scope":"decoded","mode":"record_equals","source":"parsed","schema":"frame","version":1,"where":{},"field":"ok","expected":true}]);
        previous = reference(
            &registry(&store, &project)
                .register(&id(), previous, Origin::Direct(m))
                .unwrap(),
        );
        let parser = Decoder {
            sha256: sha.clone(),
            format: "frames".into(),
            schemas: vec![RecordSchema {
                name: "frame".into(),
                version: 1,
                description: "declared result".into(),
                fields: [
                    (
                        "bytes".into(),
                        FieldSchema {
                            kind: FieldType::Unsigned,
                            unit: Some("bytes".into()),
                            required: true,
                            meaning: "output size".into(),
                        },
                    ),
                    (
                        "ok".into(),
                        FieldSchema {
                            kind: FieldType::Boolean,
                            unit: None,
                            required: true,
                            meaning: "valid frame".into(),
                        },
                    ),
                ]
                .into(),
            }],
            decode: if version == "1" { decode } else { scaled },
        };
        let b = Binding::approve(
            &store,
            "host-a",
            &previous,
            "canvas",
            Grant {
                plan: Plan::Import(parser),
                source_role: "parsed".into(),
                protected_roots: vec![],
                inputs: Default::default(),
                conditions: Default::default(),
                effects: "decode in memory".into(),
            },
        )
        .unwrap();
        let h = host(&store, &project, std::slice::from_ref(&b));
        let mut req = invocation(&previous, &b);
        assert!(h.invoke(&id(), &req).is_err());
        req.artifact = Some(input.clone());
        assert!(h.invoke(&id(), &req).is_err());
        let h = Host {
            artifact: Some(&input),
            ..h
        };
        let key = id();
        let accepted = h.invoke(&key, &req).unwrap();
        assert_eq!(accepted.state, "succeeded", "{accepted:?}");
        let report = accepted.result.unwrap();
        assert_eq!(report["sha256"], sha);
        assert_eq!(report["artifact"], input);
        assert_eq!(h.invoke(&key, &req).unwrap().run, accepted.run);
        history.push((accepted.run, expected));
        for n in [0, 1, 256, 257] {
            req.artifact = Some(retain(n.to_string().as_bytes(), Retention::Retained));
            let out = Host {
                artifact: req.artifact.as_ref(),
                ..h
            }
            .invoke(&id(), &req)
            .unwrap();
            if n > 256 {
                assert_eq!(out.state, "failed");
                assert!(out.result.unwrap().get("source").is_none());
            } else {
                let answer = select(
                    store.project(),
                    &out.run,
                    "rows",
                    store.project().revision().unwrap(),
                )
                .unwrap();
                assert_eq!(answer["result"]["value"], n);
                assert_eq!(answer["result"]["coverage"], "complete");
                assert_eq!(answer["checks"][0]["outcome"], "missing");
                assert_eq!(
                    answer["checks"][1]["outcome"],
                    if n == 1 { "passed" } else { "missing" }
                );
            }
        }
    }
    drop(store);
    let reopened = Project::open_bound(dir.path(), &project).unwrap();
    for (run, n) in history {
        let answer = select(&reopened, &run, "bytes", reopened.revision().unwrap()).unwrap();
        assert_eq!(answer["result"]["value"], n);
        assert_eq!(answer["result"]["coverage"], "partial");
    }
    assert!(!dir.path().join("starts").exists());
}

#[test]
fn registered_artifact_and_worker_respect_the_selected_scope() {
    use hunin_app::knowledge::artifact::{Import, Retention};
    use hunin_core::knowledge::{Permission, WriteAccess, retrieval::Access};
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };
    struct Scope {
        generation: AtomicU64,
        hidden: Value,
    }
    impl Access for Scope {
        fn generation(&self, _: &ProjectBinding) -> Option<u64> {
            Some(self.generation.load(Ordering::Acquire))
        }
        fn permits(&self, reference: &Value) -> bool {
            reference["id"] != self.hidden["id"]
        }
    }
    impl WriteAccess for Scope {
        fn allows(&self, _: Permission) -> bool {
            true
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    let store = Store::new(Project::create(root, "images").unwrap());
    let project = store.project().binding();
    let bytes = serde_json::to_vec(&manifest()).unwrap();
    let receipt = Import::new(&bytes, "json", Retention::Retained)
        .retain(&store, &project, &id(), || Ok(&bytes))
        .unwrap();
    let artifact = reference(&receipt);
    let def = register(&store, Origin::Artifact(artifact.clone()));
    let entry = store.resolve(&def).unwrap();
    assert_eq!(entry["body"]["provenance"]["artifact"], artifact);
    assert_eq!(entry["body"]["provenance"]["sha256"], digest(&bytes));
    let b = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
    let key = id();
    let policy = Arc::new(Scope {
        generation: AtomicU64::new(1),
        hidden: artifact,
    });
    let selected = Store::writer(store.project().clone(), policy.clone()).unwrap();
    let h = host(&selected, &project, std::slice::from_ref(&b));
    assert!(h.discover(&def, "canvas", true).is_err());
    assert!(h.invoke(&key, &invocation(&def, &b)).is_err());
    assert!(
        h.background(root, key.clone(), invocation(&def, &b))
            .is_err()
    );
    let permitted = Arc::new(Scope {
        generation: AtomicU64::new(1),
        hidden: json!({"id":"unrelated"}),
    });
    let writer = Store::writer(store.project().clone(), permitted.clone()).unwrap();
    let h = host(&writer, &project, std::slice::from_ref(&b));
    assert_eq!(
        h.discover(&def, "canvas", true).unwrap()["binding"],
        "bound"
    );
    permitted.generation.store(2, Ordering::Release);
    assert!(h.invoke(&key, &invocation(&def, &b)).is_err());
    assert!(h.background(root, key, invocation(&def, &b)).is_err());
    assert!(!root.join("starts").exists());
    assert!(
        store
            .project()
            .all_runs(Default::default(), None)
            .unwrap()
            .items
            .is_empty()
    );
}
