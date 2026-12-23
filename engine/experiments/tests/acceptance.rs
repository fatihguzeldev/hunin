use hunin_experiments::{admit, compare, outcome, schedule};
use serde_json::{Value, json};

fn two_cases() -> Value {
    json!({"cases":[{"name":"A","plan":{"argv":["first"]}},{"name":"B","plan":{"argv":["second"]},"warmups":1}],
        "budget":2,"checks":[{"field":"exit","equals":0}]})
}

#[test]
fn decisions_precede_warmup_and_unsupported_settings_are_rejected() {
    let plan = schedule(&two_cases()).unwrap();
    assert_eq!(plan["max_launches"], 3);
    assert_eq!(plan["trials"][1]["first_effect"], "warmup");
    admit(&plan, &[]).unwrap();
    let actual = json!({"status":"completed","measurement":"complete","exit":0});
    let ok = outcome(&plan, 0, &actual).unwrap();
    admit(&plan, &[ok]).unwrap();
    for bad in [
        json!({"status":"completed","exit":1}),
        json!({"status":"uncertain","exit":0}),
        json!({"status":"completed","exit":0,"measurement":"partial"}),
        json!({"status":"completed","exit":0,"checks":[{"passed":false}]}),
        json!({"status":"completed","exit":0,"preparation":"failed"}),
        json!({"status":"completed"}),
    ] {
        let result = outcome(&plan, 0, &bad).unwrap();
        assert_eq!(result["actual"], bad);
        assert!(admit(&plan, &[result]).is_err());
    }
    for key in ["reset", "unknown_stop", "retry", "stop_when"] {
        let mut method = two_cases();
        method[key] = json!(true);
        assert!(schedule(&method).is_err());
    }
    let mut method = two_cases();
    method["cases"][0]["reset"] = json!("dangerous");
    assert!(schedule(&method).is_err());
}

#[test]
fn pair_checks_defer_only_the_named_property() {
    let mut method = two_cases();
    method["checks"][0]["due"] = json!("pair");
    method["budget"] = json!(4);
    method["repetitions"] = json!(2);
    let plan = schedule(&method).unwrap();
    let bad = json!({"status":"completed","exit":1,"measurement":"complete"});
    let first = outcome(&plan, 0, &bad).unwrap();
    admit(&plan, std::slice::from_ref(&first)).unwrap();
    let second = outcome(&plan, 1, &json!({"status":"completed","exit":0})).unwrap();
    assert!(admit(&plan, &[first, second]).is_err());
    let partial = outcome(
        &plan,
        0,
        &json!({"status":"completed","measurement":"partial","exit":0}),
    )
    .unwrap();
    assert!(admit(&plan, &[partial]).is_err());
    method["checks"][0]["due"] = json!("trial");
    method["continue_on"] = json!(["failed"]);
    let plan = schedule(&method).unwrap();
    let first = outcome(&plan, 0, &bad).unwrap();
    assert_eq!(first["passed"], false);
    admit(&plan, &[first]).unwrap();
    method["checks"][0]["available"] = json!("block");
    assert!(schedule(&method).is_err());
}

#[test]
fn schedule_is_repeatable_and_bounded() {
    let mut method = two_cases();
    method["order"] = json!("balanced");
    assert!(schedule(&method).is_err());
    method["repetitions"] = json!(2);
    method["budget"] = json!(4);
    let plan = schedule(&method).unwrap();
    let order = plan["trials"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["case"].clone())
        .collect::<Vec<_>>();
    assert_eq!(json!(order), json!(["A", "B", "B", "A"]));
    method["order"] = json!("random");
    method["seed"] = json!(1234);
    assert_eq!(schedule(&method).unwrap(), schedule(&method).unwrap());
    method["max_launches"] = json!(5);
    assert!(schedule(&method).is_err());
    method["max_launches"] = json!(6);
    method["required_sources"] = json!(["process"]);
    method["cases"][0]["plan"]["sources"] = json!([{"id":"process","optional":true}]);
    assert!(schedule(&method).is_err());
    let mut replay =
        json!({"cases":[{"name":"a","plan":{},"replays":2}],"max_device_executions":2});
    assert!(schedule(&replay).is_err());
    replay["max_device_executions"] = json!(3);
    assert_eq!(schedule(&replay).unwrap()["device_executions"], 3);
}

#[test]
fn baseline_direction_controls_and_compatibility_are_independent() {
    let a = json!({"unit":"bytes","value":4096,"driver":"v1"});
    let mut b = json!({"unit":"bytes","value":1024,"driver":"v2"});
    let report = compare(
        std::slice::from_ref(&a),
        std::slice::from_ref(&b),
        &json!({}),
    )
    .unwrap();
    assert_eq!(report["difference"], -3072);
    assert_eq!(report["ratio"], 0.25);
    assert_eq!(report["conditions"]["changed"], json!(["driver"]));
    assert_eq!(report["descriptive_only"], true);
    b["unit"] = json!("cycles");
    let report = compare(&[a], &[b], &json!({})).unwrap();
    assert_eq!(report["comparable"], false);
    assert!(report["difference"].is_null());
    let report = compare(&[json!(0)], &[json!(5)], &json!({})).unwrap();
    assert_eq!(report["difference"], 5);
    assert!(report["ratio"].is_null());
    assert!(
        compare(
            &[json!({"_origin":"s","value":1})],
            &[json!({"_origin":"s","value":2})],
            &json!({})
        )
        .is_err()
    );
}

#[test]
fn elapsed_time_requires_equal_completed_work_and_visible_controls() {
    let a = json!({"value":100,"unit":"ms","completed_work":8,"controls":{"argv":["run","[redacted]"]}});
    let mut b = a.clone();
    b["value"] = json!(50);
    b["completed_work"] = json!(4);
    let report = compare(&[a], &[b], &json!({})).unwrap();
    assert_eq!(report["incompatible"], json!(["completed_work"]));
    assert!(report["difference"].is_null());
    assert!(report["ratio"].is_null());
    assert_eq!(report["conditions"]["missing"], json!(["argv"]));
    assert_eq!(report["a"]["summary"]["median"], 100);
    assert_eq!(report["b"]["summary"]["median"], 50);
}

#[test]
fn workload_measurements_require_recorded_reports_and_output_checks() {
    let method = json!({"field":"workload.units_per_second","budget_ns":100,
        "required_checks":["stdout"],"unit":"units/s"});
    let forged = json!({"workload":{"units_per_second":100},"passed":true});
    assert!(
        compare(
            std::slice::from_ref(&forged),
            std::slice::from_ref(&forged),
            &method
        )
        .is_err()
    );
    let mut plan = two_cases();
    plan["comparison"] = json!({"a":"A","b":"B","method":method});
    for case in plan["cases"].as_array_mut().unwrap() {
        case["plan"]["sources"] = json!(["sdk"]);
        case["plan"]["checks"] = json!({"stdout":"verified"});
    }
    schedule(&plan).unwrap();
    for (key, invalid) in [
        ("budget_ns", json!(0)),
        ("unit", json!("ns")),
        ("required_checks", json!(["exit"])),
        ("completed_work", json!(5)),
    ] {
        let mut bad = plan.clone();
        bad["comparison"]["method"][key] = invalid;
        assert!(schedule(&bad).is_err(), "{key}");
    }
    plan["cases"][1]["plan"]["sources"] = json!([{"id":"sdk","optional":true}]);
    assert!(schedule(&plan).is_err());
}

#[test]
fn order_statistic_interval_uses_largest_eligible_rank() {
    let a = (1..=9)
        .map(|k| json!({"value":0,"pair":k,"unit":"ms","driver":"same","passed":true}))
        .collect::<Vec<_>>();
    let mut b = (1..=9)
        .map(|k| json!({"value":k,"pair":k,"unit":"ms","driver":"same","passed":true}))
        .collect::<Vec<_>>();
    let mut method = json!({"pair_by":"pair","confidence":0.95,"direction":"lower","planned":true,"independent":true,"tolerance":4});
    let report = compare(&a[..5], &b[..5], &method).unwrap();
    assert!(report["paired"]["differences"]["interval"]["bounds"].is_null());
    let report = compare(&a[..6], &b[..6], &method).unwrap();
    let paired = &report["paired"]["differences"];
    assert_eq!(paired["median"], 3.5);
    assert_eq!(paired["interval"]["bounds"], json!([1, 6]));
    assert_eq!(paired["interval"]["coverage"], 0.96875);
    assert_eq!(report["decision"], "inconclusive");
    method["tolerance"] = json!(8);
    let report = compare(&a, &b, &method).unwrap();
    let interval = &report["paired"]["differences"]["interval"];
    assert_eq!(interval["rank"], 2);
    assert_eq!(interval["bounds"], json!([2, 8]));
    assert_eq!(interval["coverage"], 0.9609375);
    assert_eq!(report["decision"], "within tolerance");
    b[8]["passed"] = json!(false);
    assert_eq!(
        compare(&a, &b, &method).unwrap()["decision"],
        "inconclusive"
    );
    assert_eq!(
        compare(&a, &b[..8], &method).unwrap()["paired"]["unmatched"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    method["tolerance_unit"] = json!("%");
    assert!(compare(&a, &b, &method).is_err());
}

#[test]
fn altered_and_missing_checks_prevent_an_endorsement() {
    let a = (1..=9)
        .map(|i| {
            json!({"value":10,"unit":"ms","pair":i,"driver":"v1","build":"a","passed":true,
        "checks":[{"name":"output","passed":true}]})
        })
        .collect::<Vec<_>>();
    let mut b = (1..=9)
        .map(|i| {
            json!({"value":10+i,"unit":"ms","pair":i,"driver":"v1","build":"b","passed":true,
        "checks":[{"name":"output","passed":true}]})
        })
        .collect::<Vec<_>>();
    let method = json!({"pair_by":"pair","planned":true,"independent":true,"confidence":0.95,"tolerance":8,"direction":"lower",
        "controls":["driver"],"vary":["build"],"required_checks":["output"]});
    let report = compare(&a, &b, &method).unwrap();
    assert_eq!(report["decision"], "within tolerance");
    assert_eq!(report["conditions"]["planned_variation"], json!(["build"]));
    b[2]["checks"][0]["withdrawn"] = json!(true);
    let report = compare(&a, &b, &method).unwrap();
    assert_eq!(report["decision"], "inconclusive");
    assert_eq!(report["difference"], 5);
    b[2]["checks"] = json!([]);
    assert_eq!(compare(&a, &b, &method).unwrap()["checks_passed"], false);
    b[2]["driver"] = Value::Null;
    assert_eq!(
        compare(&a, &b, &method).unwrap()["conditions"]["missing"],
        json!(["driver"])
    );
    b[2]["unit"] = Value::Null;
    assert_eq!(compare(&a, &b, &method).unwrap()["comparable"], false);
}

#[test]
fn dependence_missing_positions_and_replays_do_not_increase_replication() {
    let mut a = (1..=9)
        .map(|i| json!({"pair":i,"block":0,"value":10}))
        .collect::<Vec<_>>();
    let b = (1..=9)
        .map(|i| json!({"pair":i,"block":0,"value":10+i}))
        .collect::<Vec<_>>();
    let mut method =
        json!({"pair_by":"pair","block_by":"block","independent":true,"confidence":0.95});
    let report = compare(&a, &b, &method).unwrap();
    assert_eq!(report["paired"]["blocks"][0]["differences"]["count"], 9);
    assert!(report["paired"]["differences"]["interval"]["bounds"].is_null());
    method.as_object_mut().unwrap().remove("block_by");
    method["planned_counts"] = json!({"a":10,"b":9});
    a[3]["replay"] = json!(true);
    a[4]["status"] = json!("unstarted");
    let report = compare(&a, &b, &method).unwrap();
    assert_eq!(report["a"]["counts"]["unstarted"], 2);
    assert_eq!(report["a"]["counts"]["included"], 7);
    assert_eq!(report["paired"]["differences"]["count"], 7);
    assert!(report["paired"]["differences"]["interval"]["bounds"].is_null());
    a[1]["trial_id"] = json!("same");
    a[2]["trial_id"] = json!("same");
    assert!(compare(&a, &b, &method).is_err());
}

#[test]
fn declaration_is_bound_to_both_arms_and_their_actual_check_scope() {
    let mut plan = two_cases();
    plan["comparison"] = json!({"a":"A","b":"B","method":{"field":"duration_ns","pair_by":"pair",
     "controls":["mode"],"required_checks":["exit"],"independent":true,"confidence":0.95,
     "direction":"lower","tolerance":10}});
    let scheduled = schedule(&plan).unwrap();
    assert_eq!(
        scheduled["comparison"]["positions"],
        json!({"a":[0],"b":[1]})
    );
    assert_eq!(scheduled["comparison"]["version"], 1);
    for (setting, value) in [
        ("pair_by", json!("launch")),
        ("confidence", json!(1.2)),
        ("independent", json!(false)),
        ("controls", json!([])),
        ("vary", json!(["mode"])),
        ("planned", json!(true)),
        ("field", json!("position")),
        ("unit", json!("cycles")),
        ("tolerance_unit", json!("%")),
        ("summary", json!("mean")),
        ("tolerance", json!(-1)),
        ("required_checks", json!(["stdout"])),
    ] {
        let mut bad = plan.clone();
        bad["comparison"]["method"][setting] = value;
        assert!(schedule(&bad).is_err(), "{setting}");
    }
    for (setting, value) in [
        ("checks", json!([{"case":"A","field":"exit","equals":0}])),
        ("stop_when", json!({"field":"duration_ns","equals":10})),
        ("order", json!(["A", "A"])),
    ] {
        let mut bad = plan.clone();
        bad[setting] = value;
        assert!(schedule(&bad).is_err(), "{setting}");
    }
    plan["comparison"]["b"] = json!("A");
    assert!(schedule(&plan).is_err());
}
