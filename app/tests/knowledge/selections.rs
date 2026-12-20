use super::*;
use hunin_core::records::CustomSchemas;

fn trace(p: &Project, i: &Reference, name: &str, target: &str) -> Reference {
    let run = p.create_run(i, name, json!({})).unwrap();
    let target = p.register_target(&run, target, json!({}), false).unwrap();
    let schemas = CustomSchemas::parse(&json!({"event":{"$many":{"n":"unsigned"}}})).unwrap();
    let s = p
        .register_source(
            &run,
            SourceDefinition {
                id: "trace".into(),
                target: Some(target),
                clocks: vec![],
                schemas: vec![],
                interpretation: "per request".into(),
                metadata: json!({}),
            }
            .with_custom_schemas(schemas)
            .unwrap(),
        )
        .unwrap();
    s.ready(json!({})).unwrap();
    let rows = [1, 2, 3].map(|n| {
        let key = if n == 1 { "a" } else { "b" };
        Record {
            subject: key.into(),
            operation: Some(key.into()),
            ..record(n)
        }
    });
    s.append_batch("first", &rows[..2]).unwrap();
    s.append_batch("last", &rows[2..]).unwrap();
    s.close(json!({"outcome":"complete","schemas":{"event":{"retained":3,"dropped":0,"complete":true}}})).unwrap();
    run
}

fn count(p: &Project, run: &Reference, view: u64, scope: Value) -> Value {
    let mut q = spec("count");
    let fields = q.as_object_mut().unwrap();
    fields.remove("version");
    fields.extend(scope.as_object().unwrap().clone());
    let cell = select_ad_hoc(p, run, "events", &q, view).unwrap();
    assert_eq!(cell["result"]["coverage"], "complete");
    cell
}

#[test]
fn different_record_scopes_cannot_produce_a_regression_ratio() {
    let (_dir, p, i) = project();
    let left = trace(&p, &i, "first", "display");
    let right = trace(&p, &i, "second", "worker");
    let view = p.revision().unwrap();
    let compare = |a, b| {
        let baseline = count(&p, &left, view, a);
        let changed = count(&p, &right, view, b);
        Calculation::new(&p)
            .compare(&[baseline], &[changed], view)
            .unwrap()["result"]
            .clone()
    };
    let a = json!({"subject":"a"});
    assert_eq!(compare(a.clone(), a.clone())["ratio"], 1.0);
    let one =
        json!({"records":[{"kind":"record","run":"second","source":"trace","id":"1","view":view}]});
    for (first, second) in [
        (a, json!({"subject":"b"})),
        (json!({"operation":"a"}), json!({"operation":"b"})),
        (json!({"target":"display"}), json!({"target":"worker"})),
        (json!({}), one),
        (json!({}), json!({"where":{"n":1}})),
    ] {
        let result = compare(first, second);
        assert_eq!(result["status"], "incompatible", "{result}");
        assert!(result["ratio"].is_null());
        assert!(result["difference"].is_null());
    }
}

#[test]
fn only_corrections_to_pinned_custom_members_reach_a_saved_count() {
    use hunin_app::knowledge::save;
    use hunin_core::knowledge::Store;
    let (_dir, p, i) = project();
    let run = trace(&p, &i, "first", "display");
    let at = p.revision().unwrap();
    let cell = count(&p, &run, at, json!({"subject":"b"}));
    assert_eq!(cell["result"]["value"], 2);
    let store = Store::new(p.clone());
    let id = || Project::new_id().unwrap();
    let saved = save(
        &store,
        &p.binding(),
        &id(),
        json!({"entries":[{"version":1,"kind":"selection","body":cell}]}),
    )
    .unwrap();
    let selection = json!({"kind":"entry","id":saved["entries"][0]["id"],"view":saved["revision"]});
    let row = |key| json!({"kind":"record","run":"first","source":"trace","id":key,"view":at});
    let correct = |key| {
        let association = json!({
            "version":1, "kind":"association",
            "body":{"relation":"correction","reason":"reclassified"},
            "links":[{"role":"on","ref":row("3")},{"role":"corrects_record","ref":row(key)}]
        });
        store
            .write(&p.binding(), &id(), json!({"entries":[association]}))
            .unwrap();
        p.revision().unwrap()
    };
    let evaluate = |view| {
        Calculation::new(&p)
            .evaluate(&selection, &Value::Null, &["cost"], view)
            .unwrap()["corrections"]
            .clone()
    };
    let outside = correct("1");
    let member = correct("2");
    assert_eq!(evaluate(outside), json!([]));
    assert_eq!(evaluate(member), json!([row("2")]));
    assert_eq!(store.resolve(&selection).unwrap()["body"], cell);
}
