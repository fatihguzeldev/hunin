use super::{Grant, entry, record, setup, sync, timed_read};
use hunin_core::knowledge::retrieval::Access;
use hunin_core::project::{Project, ProjectBinding};
use serde_json::{Value, json};

#[test]
fn hints_require_one_matched_checked_observation_and_never_start_work() {
    let _guard = timed_read();
    use hunin_core::knowledge::retrieval::CalculationBudget;
    struct Matched;
    impl Access for Matched {
        fn generation(&self, _: &ProjectBinding) -> Option<u64> {
            Some(0)
        }
        fn permits(&self, _: &Value) -> bool {
            true
        }
        fn evaluate(
            &self,
            _: &Value,
            _: &Value,
            _: &[&str],
            _: u64,
            _: &mut CalculationBudget,
        ) -> hunin_core::project::Result<Value> {
            Ok(json!({"state":"matched","verified":true}))
        }
    }
    let (_dir, s, _) = setup();
    let q = json!({
        "selector": {"kind":"metric","key":"encodes"},
        "use": "frequency",
        "target": {"point":"target"}
    });
    let selection = json!({"version":1,"kind":"selection","selectors":[q["selector"]],"body":{
        "method":"value","view":s.project().revision().unwrap(),"version":1,
        "inputs":[{"run":{"kind":"run","id":"run","view":s.project().revision().unwrap()}}],
        "meaning":{"quantity":"encodes","unit":"count","denominator":"one preview"},
        "result":{"coverage":"complete","value":0},"checks":[{"scope":"pixels","outcome":"passed"}]}});
    let publish = || {
        s.publish(
            &s.project().binding(),
            &Project::new_id().unwrap(),
            json!({"entries":[selection]}),
        )
        .unwrap()
    };
    publish();
    let reader = s.reader([7; 32], &Matched);
    let mut seen = Default::default();
    assert!(reader.hint(&q, &mut seen).is_none());
    sync(&s);
    let before = s.project().revision().unwrap();
    let hint = reader.hint(&q, &mut seen).unwrap();
    assert_eq!(hint["value"], 0);
    assert!(hint.to_string().len() <= 1024);
    assert!(reader.hint(&q, &mut seen).is_none());
    assert_eq!(s.project().revision().unwrap(), before);
    assert!(
        s.reader([7; 32], &Grant::default())
            .hint(&q, &mut Default::default())
            .is_none()
    );
    publish();
    sync(&s);
    assert!(reader.hint(&q, &mut Default::default()).is_none());
}

#[test]
fn active_capability_catalog_respects_replacements_without_relabeling_runs() {
    let _guard = timed_read();
    let (_dir, s, _) = setup();
    let p = s.project();
    let post = |body: Value| {
        let receipt = s
            .publish(
                &p.binding(),
                &Project::new_id().unwrap(),
                json!({"entries":[{"version":1,"kind":"capability","body":body}]}),
            )
            .unwrap();
        entry(&receipt, 0)
    };
    let grant = Grant::default();
    let reader = s.reader([0; 32], &grant);
    let original = post(
        json!({"action":"register","previous":null,"definition":{"key":"build","operation":"cold"}}),
    );
    let catalog = json!({"scope":"capabilities"});
    assert_eq!(
        reader.search(&catalog).unwrap()["items"][0]["ref"]["id"],
        original["id"]
    );
    let i = p
        .create_investigation("build-test", "targets", json!({}))
        .unwrap();
    p.create_run(&i, "old-build", json!({"capability":original}))
        .unwrap();
    sync(&s);
    let by_old = json!({"selector":{"kind":"operation","key":"cold"}});
    let current = post(
        json!({"action":"register","previous":original,"definition":{"key":"build","operation":"warm"}}),
    );
    let stale = reader
        .search(&json!({"scope":"capabilities","selector":by_old["selector"]}))
        .unwrap();
    assert_eq!(stale["search"], "partial");
    assert!(stale["items"].as_array().unwrap().is_empty());
    assert_eq!(reader.open(&original).unwrap()["head"]["id"], current["id"]);
    sync(&s);
    let historical = reader.search(&by_old).unwrap();
    assert!(historical["items"].to_string().contains("old-build"));
    let now = reader
        .search(&json!({"selector":{"kind":"operation","key":"warm"}}))
        .unwrap();
    assert!(!now["items"].to_string().contains("old-build"));
    post(json!({"action":"retire","key":"build","previous":current}));
    assert_eq!(reader.search(&catalog).unwrap()["items"], json!([]));
    assert_eq!(
        reader.open(&original).unwrap()["at_citation"]["status"],
        "active"
    );
}

#[test]
fn suggestions_keep_spelling_filters_and_scope_without_resolving_them() {
    let _guard = timed_read();
    let (_dir, s, source) = setup();
    let mut row = record(0, 0);
    row.function = Some("cache_retention".into());
    source.append(&[row]).unwrap();
    let access = Grant::default();
    let reader = s.reader([7; 32], &access);
    let mut q =
        json!({"selector":{"kind":"symbol","key":"cache_retentoin"},"run":"run","match":"fuzzy"});
    assert_eq!(reader.search(&q).unwrap()["search"], "partial");
    sync(&s);
    let suggestions = reader.search(&q).unwrap();
    let hit = &suggestions["items"][0];
    assert_eq!(hit["selector"]["key"], "cache_retention", "{suggestions}");
    assert_eq!(hit["score"], 1);
    assert_eq!(hit["next"]["arguments"]["filters"]["run"], "run");
    assert_eq!(hit["next"]["arguments"]["match"], "exact");
    assert!(hit.get("ref").is_none());
    q["match"] = json!("exact");
    assert_eq!(reader.search(&q).unwrap()["items"], json!([]));
    q["match"] = json!("text");
    q["selector"]["key"] = json!("retention CACHE");
    assert_eq!(
        reader.search(&q).unwrap()["items"][0]["selector"]["key"],
        "cache_retention"
    );
    q["selector"]["key"] = json!("retent");
    assert_eq!(reader.search(&q).unwrap()["items"], json!([]));
    q["selector"]["kind"] = json!("artifact");
    assert!(reader.search(&q).is_err());
}
