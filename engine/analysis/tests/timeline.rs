use hunin_analysis::{freeze, query};
use serde_json::json;

#[test]
fn exact_track_scope_survives_paging_and_narrowing() {
    let rows = [
        json!({"_row":"1","_generation":"a","worker":[1,"a"],"time_ns":10,"name":"work","time_bounds":[8,10]}),
        json!({"_row":"2","_generation":"a","worker":[1,"a"],"time_ns":20,"name":"work","time_bounds":[19,20]}),
        json!({"_row":"3","_generation":"a","worker":[1,"a"],"time_ns":20,"task":null,"name":"work"}),
        json!({"_row":"4","_generation":"b","worker":[1,"a"],"time_ns":20,"name":"work"}),
        json!({"_row":"5","_generation":"a","worker":[1,"b"],"time_ns":20,"name":"work"}),
        json!({"_row":"6","name":"work"}),
    ];
    let first = query(&rows, &json!({"op":"timeline","limit":1})).unwrap();
    assert_eq!(first["untimed"], 1);
    assert_eq!(first["total_rows"], 5);
    let mut page = first;
    let mut all = Vec::new();
    loop {
        all.push(page["rows"][0].clone());
        let Some(offset) = page["next_offset"].as_u64() else {
            break;
        };
        page = query(&rows, &json!({"op":"timeline","limit":1,"offset":offset})).unwrap();
    }
    assert_eq!(all.len(), 5);
    let marker = &all.iter().find(|r| r["_row"] == "2").unwrap()["_timeline"];
    assert_eq!(marker["bounds"], json!([19, 20]));
    assert_eq!(marker["shape"], "point");
    let spec = json!({"op":"timeline","where":{"name":["other","work"]},"track":marker["track"],"interval":[9,21]});
    let narrowed = freeze(&rows, &spec).unwrap();
    assert_eq!(narrowed["indeterminate"], 1);
    assert_eq!(narrowed["excluded"], 4);
    assert_eq!(narrowed["inputs"].as_array().unwrap().len(), 1);
    assert_eq!(narrowed["inputs"][0]["_row"], "2");
    assert!(query(&rows, &json!({"track":{}})).is_err());
}

#[test]
fn clock_resolution_and_clipped_spans_remain_separate() {
    let stamp = query(&[json!({"unix_ms":7})], &json!({"op":"timeline"})).unwrap();
    assert_eq!(
        stamp["rows"][0]["_timeline"]["bounds"],
        json!([7000000, 7999999])
    );
    let rows = [
        json!({"start":2,"end":7,"tick_unit":"cycles"}),
        json!({"start":5,"end":null,"tick_unit":"cycles"}),
    ];
    let timeline = query(&rows, &json!({"op":"timeline"})).unwrap();
    assert_eq!(timeline["rows"][1]["_timeline"]["shape"], "incomplete");
    let selected = query(&rows, &json!({"op":"timeline","interval":[4,6]})).unwrap();
    assert_eq!(selected["indeterminate"], 1);
    assert_eq!(
        selected["rows"][0]["_timeline"]["intersection"],
        json!([4, 6])
    );
    assert_eq!(selected["rows"][0]["end"], 7);
}

#[test]
fn an_unmapped_clock_requires_one_producer_and_one_origin() {
    let rows = [
        json!({"producer":"a","source_ns":10}),
        json!({"producer":"b","source_ns":10}),
    ];
    assert!(query(&rows, &json!({"interval":[0,20]})).is_err());
    let output = query(&rows, &json!({"op":"timeline"})).unwrap();
    let track = &output["rows"][0]["_timeline"]["track"];
    let selected = query(&rows, &json!({"track":track,"interval":[0,20]})).unwrap();
    assert_eq!(selected["included"], 1);
    let origins = [
        json!({"clock":"performance","time_origin_ms":23.5,"source_ns":10}),
        json!({"clock":"performance","time_origin_ms":25.0,"source_ns":11}),
    ];
    assert!(query(&origins, &json!({"interval":[0,20]})).is_err());
}

#[test]
fn an_interval_without_a_central_estimate_never_becomes_a_point() {
    let rows = [
        json!({"time_bounds":[4,9],"clock":"device"}),
        json!({"time_bounds":[4,9],"clock":"host"}),
    ];
    let report = query(&rows, &json!({"op":"timeline"})).unwrap();
    assert_eq!(report["untimed"], 0);
    let item = &report["rows"][0];
    assert!(item.get("time_ns").is_none());
    assert!(item["_timeline"]["at"].is_null());
    assert_eq!(item["_timeline"]["shape"], "bounded");
    assert!(query(&rows, &json!({"interval":[4,10]})).is_err());
    let focused = query(
        &rows,
        &json!({"track":item["_timeline"]["track"],"interval":[4,10]}),
    )
    .unwrap();
    assert_eq!(focused["included"], 1);
}
