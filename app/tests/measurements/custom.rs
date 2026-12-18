use super::*;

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
