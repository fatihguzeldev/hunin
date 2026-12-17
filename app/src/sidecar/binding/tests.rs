use super::*;
use crate::{
    knowledge::{
        Calculation,
        artifact::{Import, Retention},
    },
    measurements::{Origin, Registry},
    sidecar::{execution::Execution, guide, import::parser},
};

fn id() -> String {
    Project::new_id().unwrap()
}

fn entry(r: &Value) -> Value {
    json!({"kind":"entry","id":r["entries"][0]["id"],"view":r["revision"]})
}

#[test]
fn configured_capture_and_import_run_with_the_pinned_driver() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Project::create(tmp.path(), "test").unwrap();
    let store = Store::new(p.clone());
    let binding = p.binding();
    let registry = Registry {
        store: &store,
        project: &binding,
        register: true,
        artifacts: true,
    };
    let mut state = State::writer(tmp.path(), Some(&binding)).unwrap();
    let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| {
            dir.join(if cfg!(windows) {
                "python.exe"
            } else {
                "python3"
            })
        })
        .find(|path| path.is_file())
        .unwrap()
        .canonicalize()
        .unwrap();
    let workload = tmp.path().join("test.py");
    std::fs::write(&workload, "def run(): return 1\n").unwrap();
    let example = guide::guide(&json!({"topic":"host"})).unwrap();
    let mut config: Config = serde_json::from_value(example["example"].clone()).unwrap();
    config.data_root = tmp.path().to_owned();
    config.project = Some("test".into());
    config.producers.insert(
        "profile".into(),
        serde_json::from_value(
            json!({"capture":"python","executable":executable,"workload":workload}),
        )
        .unwrap(),
    );
    for producer in ["profile", "records"] {
        let mut method = json!({"format":"measurement/1","key":producer,"operation":"measure",
            "cases":{"sample":{"expected":{}}},"controls":[],"variables":[],"checks":[],
            "driver":{"kind":"capture","name":"profile","version":"1"},
            "quantities":{"rows":{"source":"profile","schema":"python.cprofile","version":2,"derive":"count","where":{},"unit":"count","population":"profile metadata","boundary":"session"}}});
        let mut invocation = json!({"kind":"method","case":"sample"});
        if producer == "records" {
            method["driver"] = json!({"kind":"import","name":"hunin.records","version":"1","sha256":parser()["sha256"]});
            method["schemas"] = json!({"event":{"$many":{"item":"string"}}});
            method["quantities"] = json!({"rows":{"source":"import","schema":"event","derive":"count","where":{},"unit":"count","population":"item events","boundary":"file"}});
            let bytes =
                br#"[{"id":"row","schema":"event","subject":"test","payload":{"item":"thing"}}]"#;
            invocation["artifact"] = entry(
                &Import::new(bytes, "hunin.records/1", Retention::Retained)
                    .retain(&store, &binding, &id(), || Ok(bytes))
                    .unwrap(),
            );
        }
        let reference = entry(
            &registry
                .register(&id(), Value::Null, Origin::Direct(method))
                .unwrap(),
        );
        let response=configure(&config,&store,&state,&json!({"action":"bind","details":{"producer":producer,"definition":reference,"case":"sample"}})).unwrap();
        invocation["definition"] = reference;
        invocation["binding_revision"] = response["receipt"]["binding_revision"].clone();
        let a = json!({"intent":invocation,"request_id":id()});
        state.reserve("hunin_measure", &a).unwrap();
        let execution = Execution {
            config: &config,
            store: &store,
            state: Some(&state),
        };
        let out = execution.run(&a).unwrap();
        assert_eq!(out["phase"], "succeeded", "{out}");
        let run = p.reference(text(&out["receipt"], "run").unwrap());
        let value = Calculation::new(&p)
            .select(&run, "rows", None, p.revision().unwrap())
            .unwrap();
        assert_eq!(value["result"]["value"], 1, "{value}");
        if producer == "profile" {
            std::fs::write(&workload, "def run(): return 2\n").unwrap();
            assert!(execution.validate(&invocation, true).is_err());
        }
    }
}
