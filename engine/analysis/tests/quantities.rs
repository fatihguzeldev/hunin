use hunin_analysis::query;
use serde_json::{Value, json};

fn row(rows: &[Value], spec: Value) -> Value {
    query(rows, &spec).unwrap()["rows"][0].clone()
}

#[test]
fn a_value_predicate_cannot_hide_a_conflicting_delivery() {
    let reports = [
        json!({"_origin":"e1","value":3}),
        json!({"_origin":"e1","value":30}),
        json!({"_origin":"e2","value":2}),
    ];
    let ambiguous = query(&reports, &json!({"op":"total","where":{"value":{"lt":5}}})).unwrap();
    assert_eq!(ambiguous["conflicts"][0]["rows"][1]["value"], 30);
    assert_eq!(ambiguous["rows"], json!([]));
    assert_eq!(
        row(&reports, json!({"op":"total","where":{"value":2}}))["value"],
        2
    );
    let session = [
        json!({"_recording":"a","_generation":"g","value":7}),
        json!({"_recording":"b","_generation":"g","value":7}),
    ];
    assert_eq!(
        query(&session, &json!({"op":"total"})).unwrap()["rows"],
        json!([])
    );
    assert_eq!(
        row(&session, json!({"op":"total","population":"rows"}))["value"],
        14
    );
}

#[test]
fn read_counters_require_established_continuity_and_matching_clock_worker_scope() {
    let mut rows = [
        json!({"kind":"metric","name":"thread_cpu_time","worker":1,"quantity":"cumulative","unit":"ns","value":100,"time_ns":0}),
        json!({"kind":"metric","name":"thread_cpu_time","worker":1,"quantity":"cumulative","unit":"ns","value":130,"time_ns":1000000000}),
    ];
    assert!(query(&rows, &json!({"op":"total"})).is_err());
    assert!(row(&rows, json!({"op":"rate"}))["rate"].is_null());
    let spec = json!({"op":"rate","counter":{"continuous":true,"extended":true}});
    let rate = row(&rows, spec.clone());
    assert_eq!(rate["unit"], "ns/s");
    assert_eq!(rate["value"], 30.0);
    rows[1]["worker"] = json!(2);
    assert!(query(&rows, &spec).is_err());
    rows[1]["worker"] = json!(1);
    rows[1]["clock_id"] = json!("second");
    assert!(query(&rows, &spec).is_err());
    assert!(query(&rows, &json!({"interval":[0,1]})).is_err());
    rows[1]["clock_id"] = Value::Null;
    rows[1]["uncertainty_ns"] = json!(1000000001);
    assert_eq!(row(&rows, spec)["reason"], "uncertain counter order");
}

#[test]
fn field_units_are_scoped_and_discovery_exposes_absent_declared_fields() {
    let rows = [
        json!({"_source":"clock","name":"span","value":3,"unit":"ns","queue":{"delay":7},"units":{"queue.delay":"ns"},"fields":{"missing":{"unit":"bytes"}}}),
        json!({"_source":"other","name":"time","value":2,"unit":"cycles"}),
    ];
    let result = query(&rows, &json!({"op":"fields"})).unwrap();
    let col = |k: &str| {
        result["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["path"] == k && r["source"] == "clock")
            .unwrap()
    };
    assert_eq!(col("queue.delay")["unit"], "ns");
    assert_eq!(col("missing")["absent"], 1);
    assert_eq!(col("missing")["unit"], "bytes");
    assert!(col("name")["unit"].is_null());
    assert_eq!(col("value")["unit"], "ns");
    assert_eq!(
        row(
            &rows,
            json!({"op":"total","where":{"_source":"clock","value":{"unit":"ns","min":2}}})
        )["value"],
        3
    );
    assert!(
        query(
            &[rows[0].clone(), json!({"name":"span","value":8})],
            &json!({"op":"total"})
        )
        .is_err()
    );
}

#[test]
fn shares_require_subset_consistency_and_compatible_units() {
    let mut rows = [json!({"value":3,"unit":"bytes","all":6,"units":{"all":"bytes"}})];
    let spec = json!({"op":"share","subset":true,"denominator":"all"});
    assert_eq!(row(&rows, spec.clone())["value"], 0.5);
    rows[0]["units"]["all"] = json!("ms");
    assert!(query(&rows, &spec).is_err());
    assert_eq!(
        row(&rows, json!({"op":"ratio","denominator":"all"}))["unit"],
        "bytes/ms"
    );
    rows[0]["units"]["all"] = json!("bytes");
    rows[0]["all"] = json!(1);
    assert!(query(&rows, &spec).is_err());
}

#[test]
fn timeline_clock_projection_selects_the_same_input_domain() {
    let rows = [
        json!({"source_ns":20,"unix_ns":1_760_000_000_000_000_123u64}),
        json!({"unix_ns":20}),
        json!({"time_ns":20}),
        json!({"time_ns":20,"clock":"monotonic"}),
    ];
    let timeline = query(&rows, &json!({"op":"timeline"})).unwrap();
    for event in timeline["rows"].as_array().unwrap() {
        let name = event.get("clock").unwrap_or(&event["clock_id"]);
        let focused = query(
            &rows,
            &json!({"op":"timeline","where":{"clock_id":name},"interval":[20,21]}),
        )
        .unwrap();
        assert_eq!(focused["included"], 1);
        assert_eq!(focused["rows"][0], *event);
    }
}
