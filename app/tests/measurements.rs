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
        bindings,
    }
}

#[test]
fn three_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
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
    drop(first);
    let store = Store::new(Project::open_bound(root, &project).unwrap());
    let v = store.project().revision().unwrap();
    let ad_hoc = probe::read(store.project(), &a.run.id, None, None).unwrap();
    assert_eq!(ad_hoc["events"].as_array().unwrap().len(), 1);
    assert_eq!(ad_hoc["events"][0]["measurement"]["value"], 13);
    let mut q = manifest()["quantities"]["encodes"].clone();
    q["source"] = ad_hoc["source"].clone();
    let original = select_ad_hoc(store.project(), &a.run, "encodes", &q, v).unwrap();
    assert_eq!(original["checks"], json!([]));
    assert_eq!(original["result"]["value"], 13);
    let registry = registry(&store, &project);
    let mut from = FromRun {
        key: "image.export".into(),
        run: json!({"kind":"run","id":a.run.id,"view":v}),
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
