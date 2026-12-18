use hunin_app::{
    knowledge::{select, select_ad_hoc},
    measurements::{Binding, FromRun, Grant, Host, Invocation, Origin, Plan, Registry, validate},
    probe::{self, ProbeInput, ProbePlan},
};
use hunin_core::{
    control::{Controller, Investigation, RequestOutcome},
    knowledge::Store,
    project::{Project, ProjectBinding},
};
use hunin_runtimes::sdk::Runtime;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

mod approval;
mod artifacts;
mod background;
mod custom;
mod jobs;
mod journey;
mod selection;

fn finished(reader: &Controller, key: &str, timeout: Duration) -> RequestOutcome {
    let until = Instant::now() + timeout;
    loop {
        if let Ok(outcome) = reader.lookup_request(key)
            && matches!(
                outcome.state.as_str(),
                "succeeded" | "failed" | "reconciled" | "cancelled"
            )
        {
            return outcome;
        }
        assert!(
            Instant::now() < until,
            "worker did not finalize {key}: {:?}",
            reader.lookup_request(key)
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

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
