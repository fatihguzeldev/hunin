use super::*;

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
