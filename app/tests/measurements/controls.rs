use super::*;
use hunin_app::{
    knowledge::{
        Calculation,
        artifact::{Import, Retention},
    },
    measurements::Decoder,
};
use hunin_core::records::{FieldSchema, FieldType, Record, RecordSchema};

#[test]
fn comparisons_require_observed_controls_from_the_method() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(Project::create(dir.path(), "reports").unwrap());
    let project = store.project().binding();
    let input = reference(
        &Import::new(b"ok", "result", Retention::Retained)
            .retain(&store, &project, &id(), || Ok(b"ok"))
            .unwrap(),
    );
    let parser = Decoder {
        sha256: digest(b"result"),
        format: "result".into(),
        schemas: vec![RecordSchema {
            name: "result".into(),
            version: 1,
            description: "verdict".into(),
            fields: [(
                "ok".into(),
                FieldSchema {
                    kind: FieldType::Boolean,
                    unit: None,
                    required: true,
                    meaning: "passed".into(),
                },
            )]
            .into(),
        }],
        decode: |bytes| {
            Ok(vec![Record {
                id: "verdict".into(),
                schema: "result".into(),
                schema_version: 1,
                subject: "report".into(),
                time: None,
                function: None,
                location: None,
                operation: None,
                payload: json!({"ok":bytes == b"ok"}),
            }])
        },
    };
    for (key, controls, expected, qualification) in [
        (
            "missing",
            json!(["input", "runtime"]),
            json!({}),
            Some("required control runtime is unobserved"),
        ),
        (
            "declared",
            json!(["input", "runtime"]),
            json!({"runtime":"python"}),
            Some("required control runtime is unobserved"),
        ),
        (
            "conflicting",
            json!(["input"]),
            json!({"input":{"sha256":digest(b"other")}}),
            Some("required control input is different"),
        ),
        ("observed", json!(["input"]), json!({}), None),
    ] {
        let mut m = manifest();
        m["key"] = json!(key);
        m["driver"] = json!({"kind":"import","name":"result","version":"1","sha256":parser.sha256});
        m["variables"] = json!([]);
        m["controls"] = controls;
        m["cases"]["canvas"]["expected"] = expected;
        m["quantities"] = json!({"rows":{"population":"verdicts","boundary":"report","source":"parsed","schema":"result","version":1,"where":{},"unit":"count","derive":"count"}});
        m["checks"] = json!([{"scope":"verdict","mode":"record_equals","source":"parsed","schema":"result","version":1,"where":{},"field":"ok","expected":true}]);
        let method = register(&store, Origin::Direct(m));
        let binding = Binding::approve(
            &store,
            "host-a",
            &method,
            "canvas",
            Grant {
                plan: Plan::Import(parser.clone()),
                source_role: "parsed".into(),
                protected_roots: vec![],
                inputs: Default::default(),
                conditions: Default::default(),
                effects: "decode".into(),
            },
        )
        .unwrap();
        let host = Host {
            artifact: Some(&input),
            ..host(&store, &project, std::slice::from_ref(&binding))
        };
        let mut req = invocation(&method, &binding);
        req.artifact = Some(input.clone());
        let runs = (0..4)
            .map(|_| host.invoke(&id(), &req).unwrap().run)
            .collect::<Vec<_>>();
        let view = store.project().revision().unwrap();
        let cells = runs
            .iter()
            .map(|run| select(store.project(), run, "rows", view).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            cells[0]["conditions"]["observed"]["input"]["sha256"],
            digest(b"ok")
        );
        let mut calc = Calculation::new(store.project());
        let comparison = calc.compare(&cells[..2], &cells[2..], view).unwrap();
        let result = &comparison["result"];
        assert_eq!(result["checks_preserved"], true, "{result}");
        if let Some(reason) = qualification {
            assert_eq!(result["status"], "conditional", "{key}: {result}");
            assert_eq!(result["qualifications"], json!([reason]));
        } else {
            assert_eq!(result["status"], "compatible", "{result}");
        }
    }
}
