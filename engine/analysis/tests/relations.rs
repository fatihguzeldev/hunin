use hunin_analysis::{freeze, query};
use serde_json::json;

#[test]
fn reporting_the_same_label_is_not_a_unique_join() {
    let rows = [
        json!({"_row":"1","_generation":"a","links":[{"from":{"task":"work"},"to":2,"type":"send","id":"a"}]}),
        json!({"_row":"2","_generation":"a","links":[{"from":{"task":"work"},"to":4,"type":"send","id":"a"}]}),
        json!({"_row":"3","_generation":"b","links":[{"from":{"task":"work"},"to":4,"type":"send","id":"a","authority":"derived","evidence":12}]}),
    ];
    let q = json!({"op":"relations","from":{"task":"work"}});
    let answer = freeze(&rows, &q).unwrap();
    assert_eq!(answer["relations"]["conflicting_reports"], 2);
    assert_eq!(answer["relations"]["scopes"], 2);
    assert_eq!(answer["rows"][2]["basis"], "reported inference");
    let scoped = json!({"op":"relations","node":4,"relation_scope":answer["rows"][2]["scope"]});
    let filtered = query(&rows, &scoped).unwrap();
    assert_eq!(filtered["rows"], json!([answer["rows"][2]]));
    assert_eq!(filtered["relations"]["status"], "reported");
    assert_eq!(
        query(&rows, &json!({"op":"relations","to":2})).unwrap()["rows"][0]["conflicting"],
        true
    );
    assert_eq!(
        query(&rows, &json!({"op":"relations","node":"absent"})).unwrap()["relations"]["status"],
        "no matching link in selected evidence"
    );
    assert_eq!(
        query(&rows[1..], &q).unwrap()["relations"]["status"],
        "multiple candidate scopes"
    );
    assert!(query(&rows, &json!({"op":"rows","node":4})).is_err());
}

#[test]
fn overlap_reports_uncertainty_and_unrelated_clocks_without_assigning_costs() {
    let rows = [
        json!({"_row":"a","time_ns":10,"end_ns":20,"time_bounds":[10,10],"clock":"shared"}),
        json!({"_row":"b","time_ns":19,"end_ns":33,"clock":"shared","value":14}),
        json!({"_row":"c","time_ns":20,"clock":"shared"}),
        json!({"_row":"d","time_ns":10,"clock":"shared","time_bounds":[8,12]}),
        json!({"_row":"e","time_ns":12,"clock":"other"}),
        json!({"_row":"f","value":1}),
        json!({"_row":"g","time_ns":12,"clock":"shared","end_ns":null}),
    ];
    let q = json!({"op":"overlap","anchor":"a"});
    let answer = freeze(&rows, &q).unwrap();
    let totals = &answer["overlap"];
    for (key, count) in [
        ("definite", 1),
        ("possible", 1),
        ("disjoint", 1),
        ("unrelated", 1),
        ("unknown", 2),
    ] {
        assert_eq!(totals[key], count, "{key}");
    }
    assert_eq!(answer["rows"][0]["intersection"], json!([19, 20]));
    assert_eq!(answer["rows"][1]["status"], "possible");
    assert!(
        answer["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r.get("link").is_none() && r.get("value").is_none())
    );
    assert!(query(&rows[1..], &q).is_err());
    assert!(query(&rows, &json!({"op":"overlap","anchor":"d"})).is_err());
    assert!(
        query(
            &rows,
            &json!({"op":"overlap","anchor":"a","where":{"_row":"c"}})
        )
        .is_err()
    );
}
