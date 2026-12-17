use hunin_app::{
    knowledge::{select, select_ad_hoc},
    measurements::{Binding, FromRun, Grant, Host, Invocation, Origin, Plan, Registry, validate},
    probe::{self, ProbeInput, ProbePlan},
};
use hunin_core::{
    control::Investigation,
    knowledge::Store,
    project::{Project, ProjectBinding},
};
use hunin_runtimes::sdk::Runtime;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[path = "measurements/jobs.rs"]
mod jobs;

#[path = "measurements/journey.rs"]
mod journey;

fn id() -> String {
    Project::new_id().unwrap()
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn manifest() -> Value {
    json!({
        "format":"measurement/1","key":"image.export","operation":"export",
        "selectors":[{"kind":"test","key":"preview_then_save"}],
        "driver":{"kind":"probe","name":"export-test","version":"1","collector":"metrics"},
        "cases":{"canvas":{"expected":{"consumer":"canvas"}}},
        "controls":["input","runtime","consumer"],"variables":["build"],
        "quantities":{"encodes":{"population":"encoder entries in one canvas session","boundary":"first preview request through completion of save","source":"probe","schema":"sdk.event","version":1,"where":{"kind":"counter","name":"encodes","unit":"count"},"field":"value","unit":"count","derive":"value"}},
        "checks":[{"scope":"saved","mode":"output_equals","expected":{"previews":12,"saved":1}}]
    })
}
fn registry<'a>(store: &'a Store, project: &'a ProjectBinding) -> Registry<'a> {
    Registry {
        store,
        project,
        register: true,
        artifacts: true,
    }
}
fn reference(receipt: &Value) -> Value {
    json!({"kind":"entry","id":receipt["entries"][0]["id"],"view":receipt["revision"]})
}
fn register(store: &Store, origin: Origin<'_>) -> Value {
    reference(
        &registry(store, &store.project().binding())
            .register(&id(), Value::Null, origin)
            .unwrap(),
    )
}

fn python() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .flat_map(|root| {
            if cfg!(windows) {
                [root.join("python.exe"), root.join("python3.exe")]
            } else {
                [root.join("python3"), root.join("python")]
            }
        })
        .find(|path| path.is_file())
        .expect("Python is required for SDK acceptance")
        .canonicalize()
        .unwrap()
}

const EXPORT: &str = r#"from pathlib import Path
import os
def run(h):
    root = Path(__file__).parent
    build = (root/'build').read_text()
    n = int((root/'fixture').read_text())
    calls = 0
    for i in range(n+1):
        if i == n or build == 'A':
            h.counter('encodes')
            calls += 1
    with (root/'starts').open('a') as log:
        print(n,1,calls,'inherited' if 'PATH' in os.environ else 'fixed',file=log)
    return {'previews':n,'saved':1}
"#;

fn probe_plan(root: &Path) -> ProbePlan {
    ProbePlan {
        runtime: Runtime::Python,
        profile: false,
        browser: None,
        xdebug_extension: None,
        executable: python(),
        workload: root.join("export.py"),
    }
}
fn files(root: &Path) {
    fs::write(root.join("build"), "A").unwrap();
    fs::write(root.join("fixture"), "12").unwrap();
    fs::write(root.join("export.py"), EXPORT).unwrap();
}

fn grant(root: &Path) -> Grant {
    Grant{
        plan:Plan::Probe(probe_plan(root)),
        source_role:"probe".into(),
        protected_roots:vec![root.into(),python().parent().unwrap().into()],
        inputs:[("input".into(),root.join("fixture")),("build".into(),root.join("build"))].into(),
        conditions:Default::default(),
        effects:"Python test reads approved fixture and product. Writes an external start log. No sandbox.".into(),
    }
}

fn invocation(def: &Value, b: &Binding) -> Invocation {
    Invocation {
        definition: def.clone(),
        case: "canvas".into(),
        binding_revision: b.revision().into(),
        investigation: Investigation::New {
            name: "export".into(),
            metadata: json!({}),
        },
        artifact: None,
    }
}
fn host<'a>(store: &'a Store, project: &'a ProjectBinding, bindings: &'a [Binding]) -> Host<'a> {
    Host {
        store,
        project,
        name: "host-a",
        execute: true,
        artifact: None,
        bindings,
    }
}

#[test]
fn three_sessions() {
    if let Some(dir) = std::env::var_os("HUNIN_EXPORT_FIRST_CLIENT") {
        let root = Path::new(&dir);
        let first = Project::create(root, "images").unwrap();
        let project = first.binding();
        let a = probe_plan(root)
            .measure_input(
                &first,
                project.clone(),
                id(),
                ProbeInput {
                    input: "canvas".into(),
                    collector: None,
                    function: None,
                    selectors: vec![json!({"kind":"operation","key":"export"})],
                    verified: [
                        ("build".into(), json!({"sha256":digest(b"A")})),
                        ("input".into(), json!({"sha256":digest(b"12")})),
                    ]
                    .into(),
                },
            )
            .unwrap();
        assert_eq!(a.state, "succeeded", "{a:?}");

        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "three_sessions"])
        .env("HUNIN_EXPORT_FIRST_CLIENT", root)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stdout)
    );
    let store = Store::new(Project::open(root, "images").unwrap());
    let project = store.project().binding();
    let runs = store.project().all_runs(Default::default(), None).unwrap();
    assert_eq!(runs.items.len(), 1);
    let a = &runs.items[0].reference;
    journey::discover(&store, a);
    let v = store.project().revision().unwrap();
    let ad_hoc = probe::read(store.project(), &a.id, None, None).unwrap();
    assert_eq!(ad_hoc["events"].as_array().unwrap().len(), 1);
    assert_eq!(ad_hoc["events"][0]["measurement"]["value"], 13);
    let mut q = manifest()["quantities"]["encodes"].clone();
    q["source"] = ad_hoc["source"].clone();
    let original = select_ad_hoc(store.project(), a, "encodes", &q, v).unwrap();
    assert_eq!(original["checks"], json!([]));
    assert_eq!(original["result"]["value"], 13);
    let registry = registry(&store, &project);
    let mut from = FromRun {
        sources: Default::default(),
        key: "image.export".into(),
        run: json!({"kind":"run","id":a.id,"view":v}),
        request: None,
        records: [("encodes".into(), original["inputs"][0]["record"].clone())].into(),
        additions: json!({}),
    };
    let preview = registry.preview(&from).unwrap();
    assert!(preview["invalid"].is_string());
    assert_eq!(
        preview["portable"]["quantities"]["encodes"]["where"],
        q["where"]
    );
    assert!(preview["portable"].get("checks").is_none());
    let key = id();
    assert!(
        registry
            .register(&key, Value::Null, Origin::Run(&from))
            .is_err()
    );
    from.additions = json!({"driver":{"collector":"calls"}});
    assert!(registry.preview(&from).is_err());
    assert_eq!(store.project().revision().unwrap(), v);
    from.additions = manifest();
    let receipt = registry
        .register(&key, Value::Null, Origin::Run(&from))
        .unwrap();
    assert_eq!(
        receipt,
        registry
            .register(&key, Value::Null, Origin::Run(&from))
            .unwrap()
    );
    let def = reference(&receipt);
    let expected = store.resolve(&def).unwrap();
    assert_eq!(expected["body"]["provenance"]["kind"], "from_run");
    assert_eq!(
        expected["body"]["provenance"]["records"][0],
        original["inputs"][0]["record"]
    );
    for (name, kind) in [("direct", "direct"), ("import", "manifest")] {
        let other = Store::new(Project::create(root, name).unwrap());
        let bytes = serde_json::to_vec(&manifest()).unwrap();
        let sha = digest(&bytes);
        let path = |input| Origin::Manifest {
            length: bytes.len() as u64,
            sha256: &sha,
            bytes: input,
        };
        let receipt = if kind == "direct" {
            register(&other, Origin::Direct(manifest()))
        } else {
            let binding = other.project().binding();
            let reg = Registry {
                store: &other,
                project: &binding,
                register: true,
                artifacts: true,
            };
            let key = id();
            let r = reg.register(&key, Value::Null, path(Some(&bytes))).unwrap();
            assert_eq!(r, reg.register(&key, Value::Null, path(None)).unwrap());
            reference(&r)
        };
        let saved = other.resolve(&receipt).unwrap();
        assert_eq!(saved["body"]["definition"], expected["body"]["definition"]);
        assert_eq!(saved["selectors"], expected["selectors"]);
        assert_eq!(saved["body"]["provenance"]["kind"], kind);
    }
    let log = root.join("starts");
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
    fs::write(root.join("build"), "B").unwrap();
    let binding = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
    let request = invocation(&def, &binding);
    let host = host(&store, &project, std::slice::from_ref(&binding));
    assert_eq!(
        host.discover(&def, "canvas", true).unwrap()["readiness"],
        "verified"
    );
    let key = id();
    let b = host.invoke(&key, &request).unwrap();
    assert_eq!(b.state, "succeeded", "{b:?}");
    let selection = select(
        store.project(),
        &b.run,
        "encodes",
        store.project().revision().unwrap(),
    )
    .unwrap();
    assert_eq!(selection["result"]["value"], 1);
    assert_eq!(selection["checks"].as_array().unwrap().len(), 1);
    assert_eq!(selection["checks"][0]["scope"], "saved");
    assert_eq!(selection["checks"][0]["outcome"], "passed");
    assert_eq!(
        selection["conditions"]["expected"]["build"]["sha256"],
        digest(b"B")
    );
    assert_eq!(
        fs::read_to_string(&log)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["12 1 13 inherited", "12 1 1 fixed"]
    );
    drop(store);
    let reopened = Store::new(Project::open_bound(root, &project).unwrap());
    assert_eq!(reopened.project().binding(), project);
    journey::resume(&reopened, a, &b.run);
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 2);
}

#[test]
fn malformed_or_unapproved_inputs_leave_no_head_or_revision() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(Project::create(dir.path(), "images").unwrap());
    let project = store.project().binding();
    let r = registry(&store, &project);
    let v = store.project().revision().unwrap();
    let key = id();
    for (pointer, bad) in [
        ("/driver/collector", json!("magic")),
        ("/driver/version", json!("")),
        ("/format", json!("measurement/2")),
        ("/cases", json!({})),
        ("/controls", json!(["input", "input"])),
        ("/variables", json!(["collector"])),
        ("/variables", json!(["input"])),
        ("/quantities/encodes/derive", json!("count")),
        ("/quantities/encodes/version", json!(1.0)),
        ("/quantities/encodes/where/unit", json!("ms")),
        ("/quantities/encodes/where/name", json!(["encodes"])),
        ("/key", json!("é".repeat(129))),
        ("/operation", json!("\nexport")),
        ("/operation", json!("x".repeat(513))),
        (
            "/checks",
            json!([manifest()["checks"][0], manifest()["checks"][0]]),
        ),
        (
            "/selectors",
            json!([manifest()["selectors"][0], manifest()["selectors"][0]]),
        ),
    ] {
        let mut m = manifest();
        *m.pointer_mut(pointer).unwrap() = bad;
        assert!(
            r.register(&key, Value::Null, Origin::Direct(m)).is_err(),
            "{pointer}"
        );
    }
    for field in ["argv", "include", "path", "environment"] {
        let mut m = manifest();
        m["driver"][field] = json!("untrusted");
        assert!(validate(&m).is_err());
    }
    let mut m = manifest();
    m["key"] = json!("é".repeat(128));
    m["operation"] = json!("x".repeat(512));
    m["cases"] = json!({});
    m["quantities"] = json!({});
    m["selectors"] = json!([]);
    m["checks"] = json!([]);
    for n in 0..65 {
        if n <= 16 {
            m["selectors"]
                .as_array_mut()
                .unwrap()
                .push(json!({"kind":"test","key":n.to_string()}));
            if n == 16 {
                assert!(validate(&m).is_err());
                m["selectors"].as_array_mut().unwrap().pop();
            }
        }
        m["cases"][n.to_string()] = json!({"expected":{"consumer":"canvas"}});
        m["quantities"][n.to_string()] = manifest()["quantities"]["encodes"].clone();
        m["checks"]
            .as_array_mut()
            .unwrap()
            .push(json!({"scope":n.to_string(),"mode":"output_equals","expected":null}));
        if n == 63 {
            validate(&m).unwrap();
        }
    }
    assert!(validate(&m).is_err());
    for field in ["cases", "checks", "quantities"] {
        assert!(validate(&m).is_err());
        if field == "checks" {
            m[field].as_array_mut().unwrap().pop();
        } else {
            m[field].as_object_mut().unwrap().remove("64");
        }
    }
    validate(&m).unwrap();
    for bytes in [
        vec![255],
        br#"{"key":1,"key":2}"#.to_vec(),
        vec![b' '; 65537],
    ] {
        let source = Origin::Manifest {
            sha256: &digest(&bytes),
            length: bytes.len() as u64,
            bytes: Some(&bytes),
        };
        assert!(r.register(&key, Value::Null, source).is_err());
    }
    assert_eq!(v, store.project().revision().unwrap());
    assert!(store.head("image.export", v).unwrap().is_none());
    assert!(store.receipt(&key).unwrap().is_none());
    let mut bytes = serde_json::to_vec(&manifest()).unwrap();
    bytes.resize(65536, b' ');
    let source = Origin::Manifest {
        sha256: &digest(&bytes),
        length: 65536,
        bytes: Some(&bytes),
    };
    r.register(&key, Value::Null, source).unwrap();
}

#[test]
fn pin_workload_build_and_approval_and_recover_without_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    let store = Store::new(Project::create(root, "images").unwrap());
    let project = store.project().binding();
    let def = register(&store, Origin::Direct(manifest()));
    let old = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
    let req = invocation(&def, &old);
    let before = host(&store, &project, std::slice::from_ref(&old));
    assert_eq!(
        before.discover(&def, "canvas", false).unwrap()["readiness"],
        "unchecked"
    );
    let v = store.project().revision().unwrap();
    let key = id();
    fs::write(root.join("export.py"), "raise Exception()").unwrap();
    assert_eq!(
        before.discover(&def, "canvas", true).unwrap()["readiness"],
        "stale"
    );
    assert!(before.invoke(&key, &req).is_err());
    fs::write(root.join("export.py"), EXPORT).unwrap();
    #[cfg(unix)]
    {
        fs::rename(root.join("build"), root.join("renamed")).unwrap();
        std::os::unix::fs::symlink(root.join("renamed"), root.join("build")).unwrap();
        assert!(before.invoke(&key, &req).is_err());
        fs::remove_file(root.join("build")).unwrap();
    }
    fs::write(root.join("build"), "B").unwrap();
    assert!(before.invoke(&key, &req).is_err());
    assert_eq!(v, store.project().revision().unwrap());
    assert!(!root.join("starts").exists());
    let new = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
    assert_ne!(old.revision(), new.revision());
    let req2 = invocation(&def, &new);
    let bound = host(&store, &project, std::slice::from_ref(&new));
    assert!(bound.invoke(&key, &req).is_err());
    let b = bound.invoke(&key, &req2).unwrap();
    let third = Host {
        name: "host-c",
        execute: false,
        ..host(&store, &project, &[])
    };
    let denied = third.discover(&def, "canvas", true).unwrap();
    assert!(denied.get("binding_revision").is_none() && denied.get("effects").is_none());
    assert!(third.invoke(&id(), &req2).is_err());
    fs::remove_file(root.join("export.py")).unwrap();
    let r = registry(&store, &project);
    let retirement = r.retire(&id(), "image.export", def.clone()).unwrap();
    assert!(bound.invoke(&id(), &req2).is_err());
    assert!(third.invoke(&key, &req).is_err());
    let later = Store::new(Project::open_bound(root, &project).unwrap());
    let recovered = Host {
        store: &later,
        ..third
    }
    .invoke(&key, &req2)
    .unwrap();
    assert_eq!(recovered.run, b.run);
    assert_eq!(recovered.result, b.result);
    assert_eq!(
        fs::read_to_string(root.join("starts"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let restored = r
        .register(&id(), reference(&retirement), Origin::Direct(manifest()))
        .unwrap();
    assert_ne!(reference(&restored), def);
}

#[test]
fn sdk_selection_preserves_gaps_ambiguity_units_and_output_scope() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    let store = Store::new(Project::create(root, "images").unwrap());
    let project = store.project().binding();
    let mut m = manifest();
    m["quantities"]["encodes"]["where"]["kind"] = json!("measure");
    m["checks"][0]["expected"] = Value::Null;
    let def = register(&store, Origin::Direct(m));
    for (code, value, reason, coverage, check) in [
        (
            "return None",
            Value::Null,
            json!("missing"),
            "complete",
            "passed",
        ),
        (
            "h.measure('encodes',0,'count')",
            json!(0),
            Value::Null,
            "complete",
            "passed",
        ),
        (
            "h.measure('encodes',1,'count'); h.measure('encodes',1,'count')",
            Value::Null,
            json!("ambiguous"),
            "complete",
            "passed",
        ),
        (
            "h.measure('encodes',1,'count'); h.measure('encodes',1,'ms')",
            Value::Null,
            json!("unit mismatch"),
            "partial",
            "passed",
        ),
        (
            "h.measure('encodes',1,'count'); h.span('unfinished')",
            json!(1),
            Value::Null,
            "partial",
            "passed",
        ),
        (
            "h.measure('encodes',1,'count'); return False",
            json!(1),
            Value::Null,
            "complete",
            "failed",
        ),
    ] {
        fs::write(root.join("export.py"), format!("def run(h):\n    {code}\n")).unwrap();
        let b = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
        let run = host(&store, &project, std::slice::from_ref(&b))
            .invoke(&id(), &invocation(&def, &b))
            .unwrap()
            .run;
        let reopened = Project::open_bound(root, &project).unwrap();
        let answer = select(&reopened, &run, "encodes", reopened.revision().unwrap()).unwrap();
        assert_eq!(answer["result"]["reason"], reason, "{code} {answer}");
        assert_eq!(answer["result"]["value"], value, "{code}");
        assert_eq!(answer["result"]["coverage"], coverage, "{code}");
        assert_eq!(answer["checks"][0]["outcome"], check, "{code}");
    }
}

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
fn concurrent_replacement_retirement_and_invocation_have_one_order() {
    use std::{sync::Barrier, thread};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    let store = Store::new(Project::create(root, "images").unwrap());
    let project = store.project().binding();
    let def = register(&store, Origin::Direct(manifest()));
    let reg = registry(&store, &project);
    let other = Store::new(Project::open_bound(root, &project).unwrap());
    let r = registry(&other, &project);
    let b = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
    let req = invocation(&def, &b);
    let first = host(&store, &project, std::slice::from_ref(&b));
    let second = host(&other, &project, std::slice::from_ref(&b));
    let key = id();
    let same = Barrier::new(2);
    thread::scope(|scope| {
        let a = scope.spawn(|| {
            same.wait();
            first.invoke(&key, &req).unwrap()
        });
        same.wait();
        let b = second.invoke(&key, &req).unwrap();
        assert_eq!(a.join().unwrap().run, b.run);
    });
    let log = || {
        fs::read_to_string(root.join("starts"))
            .unwrap()
            .lines()
            .count()
    };
    assert_eq!(log(), 1);
    let race = Barrier::new(3);
    let fresh = id();
    thread::scope(|scope| {
        let retire = scope.spawn(|| {
            race.wait();
            reg.retire(&id(), "image.export", def.clone())
        });
        let replace = scope.spawn(|| {
            let mut updated = manifest();
            updated["checks"][0]["expected"]["previews"] = json!(20);
            race.wait();
            r.register(&id(), def.clone(), Origin::Direct(updated))
        });
        race.wait();
        let started = first.invoke(&fresh, &req);
        let retired = retire.join().unwrap();
        let replaced = replace.join().unwrap();
        assert_ne!(retired.is_ok(), replaced.is_ok());
        let head = retired.or(replaced).unwrap();
        let revision = head["revision"].as_u64().unwrap();
        match started {
            Ok(out) => {
                let original = store
                    .resolve(&json!({"kind":"run","id":out.run.id,"view":revision-1}))
                    .unwrap();
                assert_eq!(original["id"], out.run.id);
                assert_eq!(log(), 2);
            }
            Err(_) => assert_eq!(log(), 1),
        }
        assert!(second.invoke(&id(), &req).is_err());
    });
}

#[test]
fn distinguish_two_hosts_and_reopen_on_a_third() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    let store = Store::new(Project::create(root, "images").unwrap());
    let project = store.project().binding();
    let def = register(&store, Origin::Direct(manifest()));
    let mut runs = vec![];
    for name in ["host-a", "host-b"] {
        let mut approved = grant(root);
        if name == "host-b" {
            let Plan::Probe(p) = &mut approved.plan else {
                unreachable!()
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let exe = root.join("runtime");
                fs::write(
                    &exe,
                    format!("#!/bin/sh\nexec '{}' \"$@\"\n", p.executable.display()),
                )
                .unwrap();
                fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
                p.executable = exe;
            }
            #[cfg(windows)]
            {
                fs::write(&p.workload, format!("# second driver\n{EXPORT}")).unwrap();
            }
        }
        let b = Binding::approve(&store, name, &def, "canvas", approved).unwrap();
        let bound = Host {
            name,
            ..host(&store, &project, std::slice::from_ref(&b))
        };
        runs.push(bound.invoke(&id(), &invocation(&def, &b)).unwrap());
    }
    #[cfg(unix)]
    let component = "runtime";
    #[cfg(windows)]
    let component = "driver";
    let identity = |idx: usize| &runs[idx].arguments["measurement"]["verified"][component];
    assert_ne!(identity(0), identity(1));
    drop(store);
    let store = Store::new(Project::open_bound(root, &project).unwrap());
    let third = Host {
        name: "host-c",
        ..host(&store, &project, &[])
    };
    assert_eq!(
        third.discover(&def, "canvas", true).unwrap()["binding"],
        "missing"
    );
    for run in runs {
        assert_eq!(
            select(
                store.project(),
                &run.run,
                "encodes",
                store.project().revision().unwrap()
            )
            .unwrap()["result"]["value"],
            13
        );
    }
    assert_eq!(
        fs::read_to_string(root.join("starts"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[test]
fn a_successful_capture_without_an_output_is_not_json_null() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join(if cfg!(windows) { "node.exe" } else { "node" }))
        .find(|p| p.is_file())
        .expect("Node is required for prepared capture acceptance")
        .canonicalize()
        .unwrap();
    let workload = root.join("export.cjs");
    fs::write(&workload, "exports.run = () => {};").unwrap();
    let store = Store::new(Project::create(root, "exports").unwrap());
    let project = store.project().binding();
    let mut m = manifest();
    m["driver"] = json!({"kind":"capture","name":"export-script","version":"1"});
    m["variables"] = json!([]);
    m["quantities"] = json!({"reports":{"schema":"prepared.report","population":"reports","boundary":"one execution","version":1,"where":{},"source":"script","derive":"count","unit":"count"}});
    m["checks"][0]["expected"] = Value::Null;
    let def = register(&store, Origin::Direct(m));
    let b = Binding::approve(
        &store,
        "host-a",
        &def,
        "canvas",
        Grant {
            protected_roots: vec![root.to_owned(), executable.parent().unwrap().to_owned()],
            source_role: "script".into(),
            plan: Plan::Capture {
                runtime: hunin_runtimes::RuntimeKind::Node,
                executable,
                workload,
                xdebug_extension: None,
            },
            inputs: Default::default(),
            conditions: Default::default(),
            effects: "Node script with CPU samples".into(),
        },
    )
    .unwrap();
    let launch = host(&store, &project, std::slice::from_ref(&b))
        .invoke(&id(), &invocation(&def, &b))
        .unwrap();
    assert_eq!(launch.result.as_ref().unwrap()["application_success"], true);
    let reopened = Project::open_bound(root, &project).unwrap();
    let result = select(
        &reopened,
        &launch.run,
        "reports",
        reopened.revision().unwrap(),
    )
    .unwrap();
    assert_eq!(result["checks"][0]["outcome"], "missing");
    assert_eq!(result["checks"][0]["reason"], "missing output");
}

#[test]
fn disconnected_background_workers_finish_or_accept_one_routed_cancellation() {
    use hunin_app::measurements::Cancellation;
    use hunin_core::control::Controller;
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    let store = Store::new(Project::create(root, "images").unwrap());
    let project = store.project().binding();
    let def = register(&store, Origin::Direct(manifest()));
    let recovered = Store::new(Project::open_bound(root, &project).unwrap());
    let controller = Controller::new(recovered.project().clone());
    let wait = |id: &str| {
        let until = Instant::now() + Duration::from_secs(12);
        loop {
            if let Ok(state) = controller.lookup_request(id)
                && matches!(
                    state.state.as_str(),
                    "succeeded" | "failed" | "reconciled" | "cancelled"
                )
            {
                break state;
            }
            assert!(
                Instant::now() < until,
                "owner did not finalize {:?}",
                controller.lookup_request(id)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let key = id();
    {
        let b = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
        let h = host(&store, &project, std::slice::from_ref(&b));
        let worker = h
            .background(root, key.clone(), invocation(&def, &b))
            .unwrap();
        assert_eq!(worker.launch().state, "accepted");
    }
    let completion = wait(&key);
    assert_eq!(completion.state, "succeeded");
    assert_eq!(
        fs::read_to_string(root.join("starts"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let script = "from pathlib import Path\nimport time\ndef run(h):\n    Path(__file__).with_name('running').write_text('released')\n    time.sleep(30)\n";
    fs::write(root.join("export.py"), script).unwrap();
    let b = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
    let h = host(&store, &project, std::slice::from_ref(&b));
    for after_release in [false, true] {
        let key = id();
        let worker = h
            .background(root, key.clone(), invocation(&def, &b))
            .unwrap();
        let remaining = Instant::now() + Duration::from_secs(10);
        if after_release {
            while !root.join("running").exists() {
                assert!(Instant::now() < remaining);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let stop = id();
        let before = Instant::now();
        let status = worker
            .cancel(&recovered, stop.clone(), Duration::ZERO)
            .unwrap();
        assert!(before.elapsed() < Duration::from_secs(1));
        assert!(matches!(
            status,
            Cancellation::Unconfirmed | Cancellation::Pending | Cancellation::Recorded(_)
        ));
        let cancelled = wait(&stop);
        assert_eq!(cancelled.state, "succeeded", "{cancelled:?}");
        assert_eq!(cancelled.result.unwrap()["cleanup_pending"], false);
        let replay = worker
            .cancel(&recovered, stop, Duration::from_secs(5))
            .unwrap();
        assert!(matches!(replay,Cancellation::Recorded(out) if out.state=="succeeded"));
        let terminal = wait(&key);
        assert!(matches!(
            terminal.state.as_str(),
            "cancelled" | "reconciled"
        ));
        assert_eq!(worker.launch().run, terminal.run);
        assert_eq!(
            controller.lookup_request(&key).unwrap().run,
            worker.launch().run
        );
        assert_eq!(
            h.background(root, key.clone(), invocation(&def, &b))
                .unwrap()
                .launch()
                .run,
            terminal.run
        );
        assert!(h.invoke(&key, &invocation(&def, &b)).is_err());
        assert_eq!(
            recovered
                .project()
                .requests(&terminal.run, Default::default(), None)
                .unwrap()
                .items
                .len(),
            2
        );
        let _ = fs::remove_file(root.join("running"));
    }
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

fn custom_manifest() -> Value {
    let mut v = manifest();
    v["schemas"] = json!({"summary":{"trials":[["string"]]},"release":{"$many":{"bytes":{"$type":"unsigned","unit":"bytes"}}}});
    v["quantities"]["released"] = json!({"population":"all releases","boundary":"invocation","source":"probe","schema":"release","where":{},"field":"bytes","unit":"bytes","derive":"sum"});
    v["quantities"]["encodes"]["evidence"] = json!({"kind":"occurrence_total","coverage":"exhaustive","zero":"explicit","scope":"encoder entries"});
    v["checks"] = json!([{"scope":"reported","mode":"record_equals","source":"probe","schema":"summary","where":{},"field":"trials","expected":[["first","first"],[]]}]);
    v
}

#[test]
fn validates_custom_quantity_check_and_occurrence_semantics() {
    let mut v = custom_manifest();
    validate(&v).unwrap();
    for (pointer, bad) in [
        ("/quantities/released/unit", json!("ms")),
        ("/quantities/encodes/evidence/zero", json!("empty_stream")),
        ("/checks/0/expected", json!([[false]])),
        ("/checks/0/where", json!({"trials":0})),
    ] {
        let mut bad_definition = v.clone();
        *bad_definition.pointer_mut(pointer).unwrap() = bad;
        assert!(validate(&bad_definition).is_err(), "{pointer}");
    }
    v["quantities"]["released"]["version"] = json!(1);
    assert!(validate(&v).is_err());
    v["quantities"] = json!({});
    validate(&v).unwrap();
}

#[test]
fn one_off_and_registered_custom_quantities_reopen_with_identical_contracts() {
    use hunin_app::knowledge::Calculation;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    fs::write(
        root.join("export.py"),
        r#"def run(h):
    h.counter('encodes')
    h.record('summary', {'trials': [['first','first'],[]]})
    h.record('release', {'bytes':4096})
    h.record('release', {'bytes':2048})
    h.complete('release')
    return {'saved': 1}
"#,
    )
    .unwrap();
    let project = Project::create(root, "images").unwrap();
    let binding = project.binding();
    let v = custom_manifest();
    let once = probe_plan(root)
        .measure_custom(
            &project,
            binding.clone(),
            id(),
            ProbeInput {
                input: "canvas".into(),
                collector: None,
                function: None,
                selectors: vec![],
                verified: Default::default(),
            },
            json!({"schemas":v["schemas"],"quantities":v["quantities"],"checks":v["checks"]}),
        )
        .unwrap();
    assert_eq!(once.state, "succeeded", "{once:?}");
    let view = project.revision().unwrap();
    drop(project);
    let store = Store::new(Project::open(root, "images").unwrap());
    let mut calc = Calculation::new(store.project());
    let outputs = calc.outputs(&once.run, view).unwrap();
    assert_eq!(outputs["schemas"]["summary"]["complete"], true, "{outputs}");
    assert_eq!(outputs["checks"][0]["outcome"], "passed");
    let scalar = &outputs["quantities"]["released"];
    assert_eq!(scalar["result"]["value"], 6144, "{scalar}");
    assert_eq!(scalar["result"]["coverage"], "complete");
    assert_eq!(outputs["quantities"]["encodes"]["result"]["value"], 1);
    let members = calc.members(scalar, 0, 16).unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(
        store.resolve(&members[0]).unwrap()["payload"]["bytes"],
        4096
    );
    assert_eq!(
        store.resolve(&members[1]).unwrap()["payload"]["bytes"],
        2048
    );
    let mut additions = v.clone();
    additions.as_object_mut().unwrap().remove("schemas");
    let source = FromRun {
        key: "image.export".into(),
        run: json!({"kind":"run","id":once.run.id,"view":view}),
        request: None,
        sources: Default::default(),
        records: Default::default(),
        additions,
    };
    let def = register(&store, Origin::Run(&source));
    assert_eq!(
        store.resolve(&def).unwrap()["body"]["definition"]["schemas"],
        v["schemas"]
    );
    let b = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
    let request = invocation(&def, &b);
    let run = host(&store, &binding, &[b])
        .invoke(&id(), &request)
        .unwrap();
    assert_eq!(run.state, "succeeded", "{run:?}");
    let replay = calc
        .outputs(&run.run, store.project().revision().unwrap())
        .unwrap();
    assert_eq!(replay["schemas"], outputs["schemas"]);
    assert_eq!(replay["checks"][0]["outcome"], "passed");
    assert_eq!(replay["quantities"]["released"]["result"]["value"], 6144);
}
