use hunin_app::knowledge::{assess, condition_identity, validate_snapshot};
use serde_json::{Value, json};

fn snapshot() -> Value {
    let keys = [
        "build",
        "mapping",
        "driver",
        "dependencies",
        "input",
        "config",
        "runtime",
        "collector",
        "caller",
        "clock",
        "host",
        "warmup",
        "oracle",
        "consumer",
    ];
    json!({"subject":{"kind":"operation","key":"preview"},"point":"execution",
    "run":{"kind":"run","id":"1","view":1},
    "facts":keys.iter().map(|key|json!({"key":key,"value":"A","basis":"observed","source":{"method":"closure/1","role":key}})).collect::<Vec<_>>(),
    "missing":[]})
}

#[test]
fn transfer_is_per_use_and_preserves_all_missing_controls() {
    let original = snapshot();
    let check = |target: &Value, usage: &str| assess(&original, target, &[usage], &[], 5).unwrap();
    let mut now = original.clone();
    now["facts"][8]["value"] = json!("debounce");
    assert_eq!(check(&now, "frequency")["changed"], json!(["caller"]));
    assert_eq!(check(&now, "cost")["state"], "matched");
    now["facts"][3]["value"] = json!("new generated library");
    now["facts"].as_array_mut().unwrap().remove(10);
    let answer = check(&now, "cost");
    assert_eq!(answer["state"], "changed");
    assert_eq!(answer["changed"], json!(["dependencies"]));
    assert_eq!(answer["missing"], json!(["host"]));
    now["facts"][12]["value"] = json!("live_size");
    assert_eq!(check(&now, "constraint")["changed"], json!(["consumer"]));
    for (index, reason, usage) in [
        (3, "incomplete", "operation"),
        (1, "ambiguous", "location"),
        (1, "unstable", "location"),
    ] {
        let mut now = original.clone();
        let key = now["facts"].as_array_mut().unwrap().remove(index)["key"].clone();
        now["missing"] = json!([{"key":key,"reason":reason}]);
        let answer = assess(&now, &now, &[usage], &[], 6).unwrap();
        assert_eq!(answer["state"], "unknown");
        assert_eq!(answer["reasons"][key.as_str().unwrap()], reason);
    }
    let mut prepared = original.clone();
    prepared["point"] = json!("preparation");
    assert_eq!(check(&prepared, "operation")["state"], "unknown");
    assert_eq!(check(&Value::Null, "cost")["state"], "unknown");
    assert_eq!(
        assess(&original, &original, &[], &[], 5).unwrap()["missing"],
        json!(["use"])
    );
}

#[test]
fn facts_are_typed_and_no_client_can_attest_a_host_observation() {
    let mut body = snapshot();
    assert!(validate_snapshot(&body, false).is_err());
    body["facts"][0]["source"] = json!({"declaration":true});
    assert!(validate_snapshot(&body, true).is_err());
    body["facts"][0]["basis"] = json!("declared");
    assert_eq!(
        assess(&body, &body, &["location"], &[], 1).unwrap()["state"],
        "unknown"
    );
    body["missing"] = json!([{"key":"build","reason":"absent"}]);
    assert!(validate_snapshot(&body, true).is_err());
    assert_ne!(
        condition_identity(&[("build".into(), json!(1))].into()).unwrap(),
        condition_identity(&[("build".into(), json!("1"))].into()).unwrap()
    );
}
