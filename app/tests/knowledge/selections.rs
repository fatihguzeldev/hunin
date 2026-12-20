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
    s.append_batch("batch", &rows).unwrap();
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
