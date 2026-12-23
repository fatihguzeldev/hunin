use hunin_analysis::{decode, deterioration, distribution, query};
use serde_json::{Value, json};

fn answer(rows: &[Value], spec: Value) -> Value {
    query(rows, &spec).unwrap()["rows"][0].clone()
}

#[test]
fn repeated_events_are_distinct_from_deliveries() {
    let mut rows = [
        json!({"_origin":"e1","value":2}),
        json!({"_origin":"e2","value":30}),
        json!({"_origin":"e2","value":30}),
        json!({"_origin":"e3","value":4}),
    ];
    let spec = json!({"op":"distribution","percentiles":[60]});
    let result = answer(&rows, spec.clone());
    assert_eq!(result["sum"], 36);
    assert_eq!(result["mean"], 12);
    assert_eq!(result["median"], 4);
    assert_eq!(result["percentiles"]["60"], 4);
    let result = answer(
        &rows,
        json!({"op":"distribution","population":"rows","percentiles":[60]}),
    );
    assert_eq!(result["sum"], 66);
    assert_eq!(result["mean"], 16.5);
    assert_eq!(result["median"], 17);
    assert_eq!(result["percentiles"]["60"], 30);
    rows[1]["value"] = json!(3);
    let result = query(&rows, &spec).unwrap();
    assert_eq!(result["rows"], json!([]));
    assert_eq!(result["conflicts"][0]["rows"].as_array().unwrap().len(), 2);
    assert_eq!(
        answer(&rows, json!({"op":"total","where":{"_origin":["e1","e3"]}}))["value"],
        6
    );
    rows[2]["value"] = json!(3);
    assert_eq!(answer(&rows, json!({"op":"total"}))["value"], 9);
    assert_eq!(answer(&rows, json!({"op":"count"}))["value"], 4);
    assert_eq!(
        answer(&rows, json!({"op":"count","population":"events"}))["value"],
        3
    );
}

#[test]
fn recursive_self_and_inclusive_and_stable_position_pages() {
    let mut rows = [
        json!({"stack":["A","B","A"],"weight":4,"_row":"s1"}),
        json!({"stack":["A","C"],"weight":2,"_row":"s2"}),
    ];
    let summary = query(&rows, &json!({"op":"ranking"})).unwrap();
    assert_eq!(summary["total"], 6);
    assert_eq!(summary["rows"][0]["frame"], "A");
    assert_eq!(summary["rows"][0]["inclusive"], 6);
    assert_eq!(summary["rows"][0]["self"], 4);
    assert_eq!(summary["rows"][1]["inclusive"], 4);
    assert_eq!(summary["rows"][2]["self"], 2);
    let all = query(&rows, &json!({"op":"paths"})).unwrap();
    let mut offset = 0;
    let mut found = vec![];
    loop {
        let part = query(&rows, &json!({"op":"paths","limit":1,"offset":offset})).unwrap();
        assert_eq!(part["total"], 6);
        found.push(part["rows"][0].clone());
        let Some(next) = part["next_offset"].as_u64() else {
            break;
        };
        offset = next;
    }
    assert_eq!(found.len(), 4);
    assert_eq!(all["rows"], json!(found));
    assert_eq!(found[2]["stack"], json!(["A", "B", "A"]));
    assert_eq!(
        answer(&rows, json!({"op":"callers","frame":"A"}))["frame"],
        "B"
    );
    assert_eq!(
        answer(&rows, json!({"op":"callees","frame":"A"}))["frame"],
        "B"
    );
    rows[1]["stack"][1] = Value::Null;
    let summary = query(&rows, &json!({"op":"ranking"})).unwrap();
    assert_eq!(summary["unresolved"], 2);
    assert_eq!(summary["rows"][0]["self"], 4);
}

#[test]
fn explicit_profile_weights_never_substitute_a_unit() {
    let mut rows = [
        json!({"stack":["fn"],"weights":[{"type":"samples","unit":"count","value":3},{"type":"cpu","unit":"nanoseconds","value":30000000}]}),
    ];
    for (measure, total) in [("samples/count", 3), ("cpu/nanoseconds", 30_000_000)] {
        let summary = query(&rows, &json!({"op":"ranking","measure":measure})).unwrap();
        assert_eq!(summary["total"], total);
        assert_eq!(summary["rows"][0]["self"], total);
    }
    for spec in [
        json!({"op":"ranking"}),
        json!({"op":"ranking","measure":"cpu/ms"}),
        json!({"interval":[0,1]}),
        json!({"where":{"worker":"x"}}),
    ] {
        assert!(query(&rows, &spec).is_err());
    }
    rows[0]["weights"][1] = rows[0]["weights"][0].clone();
    assert!(query(&rows, &json!({"op":"paths","measure":"samples/count"})).is_err());
}

#[test]
fn windows_clip_spans_and_do_not_impute_mapped_points() {
    let rows = [
        json!({"time":20}),
        json!({"start":15,"end":22}),
        json!({"time_bounds":[18,21]}),
    ];
    for (interval, count, occupied, unknown) in [
        ([10, 20], 1, 5, 1),
        ([20, 30], 2, 2, 1),
        ([20, 20], 0, 0, 0),
    ] {
        let result = query(&rows, &json!({"interval":interval,"op":"occupancy"})).unwrap();
        assert_eq!(result["included"], count);
        assert_eq!(result["indeterminate"], unknown);
        assert_eq!(result["rows"][0]["occupied"], occupied);
    }
    assert!(query(&rows, &json!({"interval":[30,20]})).is_err());
    let overlaps = [json!({"start":2,"end":10}), json!({"start":5,"end":13})];
    let cost = answer(&overlaps, json!({"op":"occupancy"}));
    assert_eq!(cost["overlap"], 5);
    assert_eq!(cost["occupied"], 11);
}

#[test]
fn cumulative_rates_require_wrap_and_continuity_evidence() {
    let mut rows = [
        json!({"time_ns":0,"value":100}),
        json!({"time_ns":1000000000,"value":110}),
    ];
    let mut spec = json!({"op":"rate","modulus":256,"continuous":true});
    assert!(answer(&rows, spec.clone())["rate"].is_null());
    spec["max_increment"] = json!(255);
    assert_eq!(answer(&rows, spec)["change"], 10);
    let wrapped = json!({"op":"rate","modulus":256,"continuous":true,"wraps":1});
    assert_eq!(answer(&rows, wrapped)["rate"], 266.0);
    rows[1]["value"] = json!(366);
    let extended = json!({"op":"rate","extended":true,"continuous":true});
    assert_eq!(answer(&rows, extended.clone())["rate"], 266.0);
    rows[1]["reset"] = json!("unknown");
    assert!(answer(&rows, extended.clone())["rate"].is_null());
    rows[1]["clock"] = json!("unrelated");
    assert!(query(&rows, &extended).is_err());
}

#[test]
fn nested_presence_zero_null_absence_and_source_units() {
    let mut rows = [
        json!({"queue":{"delay":0}}),
        json!({"queue":{"delay":7}}),
        json!({"queue":{"delay":7}}),
        json!({"queue":{"delay":null}}),
        json!({}),
    ];
    for row in &mut rows {
        row["units"] = json!({"queue.delay":"ns"});
    }
    for (test, count) in [
        (json!(0), 1),
        (json!(null), 1),
        (json!({"present":false}), 1),
        (json!({"present":true}), 4),
    ] {
        assert_eq!(
            query(&rows, &json!({"where":{"queue.delay":test}})).unwrap()["included"],
            count
        );
    }
    let spec = json!({"where":{"queue.delay":{"min":7,"unit":"ns"}},"group_by":"queue.delay"});
    let result = answer(&rows, spec.clone());
    assert_eq!(result["count"], 2);
    rows[1]["units"]["queue.delay"] = json!("cycles");
    assert!(query(&rows, &spec).is_err());
    assert!(query(&rows, &json!({"group_by":"queue.delay"})).is_err());
    let per_source = json!({"group_by":["_source","queue.delay"]});
    for row in &mut rows {
        row["_source"] = json!("timer");
    }
    assert!(query(&rows, &per_source).is_err());
    rows[1]["_source"] = json!("counter");
    assert!(query(&rows, &per_source).is_ok());
}

#[test]
fn order_statistics_outlier_fences_and_precision() {
    let values = [1, 2, 3, 4, 5, 6, 7, 20].map(Value::from);
    let d = distribution(&values, &json!({"iqr":1.5,"percentiles":[50]})).unwrap();
    assert_eq!(d["iqr"]["flagged_indices"], json!([7]));
    assert_eq!(d["iqr"]["upper"], 12.);
    assert_eq!(d["median"], 4.5);
    assert_eq!(d["percentiles"]["50"], 4);
    assert_eq!(d["count"], 8);
    let v = deterioration(&json!([2, 5]), "higher", &json!(0)).unwrap();
    assert_eq!(v["bounds"], json!([-5., -2.]));
    assert_eq!(v["decision"], "within tolerance");
    let rows = [
        json!({"value":9007199254740993u64}),
        json!({"value":9007199254740992u64}),
    ];
    assert_eq!(
        answer(&rows, json!({"op":"total"}))["value"],
        18014398509481985u64
    );
    assert_eq!(
        answer(&rows, json!({"sort":"value"}))["value"],
        9007199254740992u64
    );
    assert!(
        query(
            &[json!({"value":u64::MAX}), json!({"value":1})],
            &json!({"op":"total"})
        )
        .is_err()
    );
}

#[test]
fn native_profiles_preserve_clock_and_paths() {
    let trace = json!({"traceEvents":[{"ts":10,"dur":4,"name":"paint","ph":"X","pid":1,"tid":2,"args":{"area":42}}]});
    let rows = decode("chromium-trace", &serde_json::to_vec(&trace).unwrap()).unwrap();
    assert_eq!(rows[0]["native"]["args"]["area"], 42);
    assert_eq!(answer(&rows, json!({"op":"occupancy"}))["occupied"], 4000);
    let thread = json!({"stringTable":["A","B"],"stackTable":{"schema":{"prefix":0,"frame":1},"data":[[null,0],[0,1]]},
        "frameTable":{"schema":{"location":0},"data":[[0],[1]]},"samples":{"schema":{"time":0,"stack":1},"data":[[0.75,1]]}});
    let profile = json!({"meta":{"version":36,"sampleUnits":{"time":"ms"}},"threads":[thread]});
    let rows = decode("firefox-profiler", &serde_json::to_vec(&profile).unwrap()).unwrap();
    assert_eq!(rows[2]["time_ns"], 750_000);
    assert_eq!(rows[2]["stack"][1]["name"], "B");
    assert_eq!(query(&rows, &json!({"op":"ranking"})).unwrap()["total"], 1);
    let mut profile = json!({"nodes":[{"id":1,"callFrame":{"functionName":"A"},"children":[2]},{"id":2,"callFrame":{"functionName":"B"}}],
        "samples":[2],"timeDeltas":[5],"startTime":10});
    let rows = decode("cpuprofile", &serde_json::to_vec(&profile).unwrap()).unwrap();
    assert_eq!(rows[3]["time_ns"], 15_000);
    assert_eq!(rows[3]["stack"][1]["name"], "B");
    profile["nodes"][1]["children"] = json!([1]);
    assert!(decode("cpuprofile", &serde_json::to_vec(&profile).unwrap()).is_err());
}

#[test]
fn native_aggregate_preserves_thread_and_exact_leaf_remainders() {
    let input = "Code Type: ARM64\nReport Version: 7\nCall graph:\n    20 Thread_123 main\n      20 hot_a  (in fixture) + 8,12,...  [0x1008,0x100c,...]  /build/fixture.cpp:17\n        10 leaf  (in fixture) + 4  [0x1014]\n        6 ???  (in fixture) [0x1080]\n    9 Thread_456 background\n      9 hot_a  (in fixture) + 8  [0x1008]\nTotal number in stack:\nBinary Images:\n  0x1000 - 0x1fff +fixture (0) <12345678-1234-1234-1234-1234567890AB> /build/fixture\n";
    let rows = decode("macos-sample", input.as_bytes()).unwrap();
    let result = query(&rows, &json!({"op":"ranking","measure":"wall/count"})).unwrap();
    assert_eq!(result["total"], 29);
    assert_eq!(result["unresolved"], 6);
    assert_eq!(result["rows"][0]["inclusive"], 29);
    assert_eq!(result["rows"][0]["self"], 13);
    let thread = query(&rows, &json!({"op":"ranking","where":{"worker":123}})).unwrap();
    assert_eq!(thread["total"], 20);
    assert_eq!(thread["rows"][0]["frame"]["addresses_truncated"], true);
    assert_eq!(thread["rows"][0]["frame"]["line"], 17);
    assert!(query(&rows, &json!({"op":"ranking","interval":[0,1]})).is_err());
    assert!(
        decode(
            "macos-sample",
            input.replace("10 leaf", "16 leaf").as_bytes()
        )
        .is_err()
    );
    assert!(
        decode(
            "macos-sample",
            input.replace("Version: 7", "Version: 8").as_bytes()
        )
        .is_err()
    );
}

#[test]
fn frozen_answers_bind_whole_population_and_relevance_requires_authority() {
    use hunin_analysis::{freeze, relevance};
    let rows = [
        json!({"_row":"r1","_artifact":"a","value":1}),
        json!({"_row":"r2","_artifact":"b","value":3}),
    ];
    let frozen = freeze(&rows, &json!({"limit":1})).unwrap();
    assert_eq!(frozen["rows"], json!(rows));
    assert_eq!(frozen["inputs"][1]["_artifact"], "b");
    assert!(freeze(&rows, &json!({"max_bytes":8})).is_err());
    let original = json!({"driver":"a","check":"passed"});
    let changed = json!({"driver":"b","check":"withdrawn"});
    assert_eq!(
        relevance(&original, &changed, false).unwrap(),
        relevance(&original, &original, false).unwrap()
    );
    assert_eq!(
        relevance(&original, &original, true).unwrap()["assessment"],
        "supported"
    );
    assert_eq!(
        relevance(&original, &changed, true).unwrap()["blocked"],
        json!(["check"])
    );
    assert_eq!(
        relevance(&original, &json!({"driver":"a"}), true).unwrap()["assessment"],
        "inconclusive"
    );
}

#[test]
fn scoped_boundaries_and_links_keep_uncertainty_and_unrelated_work_separate() {
    let rows = [
        json!({"kind":"start","operation":"one","name":"work","_generation":"a","time_bounds":[1,3]}),
        json!({"kind":"start","operation":"one","name":"work","_generation":"b","time":4}),
        json!({"kind":"end","operation":"one","name":"work","_generation":"a","time_bounds":[8,10]}),
        json!({"kind":"custom","links":[{"type":"handoff","from":"one","to":"dispatch:3","authority":"sdk"}]}),
    ];
    let result = query(&rows, &json!({"op":"operations"})).unwrap();
    assert_eq!(result["rows"][0]["duration_bounds"], json!([5, 9]));
    assert!(result["rows"][0]["duration"].is_null());
    assert_eq!(result["rows"][1]["status"], "incomplete");
    let a = answer(&rows, json!({"op":"relations","from":"one"}));
    let b = answer(&rows, json!({"op":"relations","to":"dispatch:3"}));
    assert_eq!(a, b);
    assert_eq!(a["link"]["authority"], "sdk");
    let means = [
        json!({"value":2,"weight":3,"unit":"ms","units":{"weight":"calls"}}),
        json!({"value":6,"weight":1,"unit":"ms","units":{"weight":"calls"}}),
    ];
    assert_eq!(
        answer(
            &means,
            json!({"op":"weighted_mean","weight_field":"weight"})
        )["value"],
        3.0
    );
}

#[test]
fn timeline_clock_precision_and_ticks_share_one_authority() {
    let a = json!({"time_ns":10,"source_ns":100,"unix_ms":5000});
    let b = json!({"source_ns":200,"unix_ms":7000});
    let c = json!({"unix_ms":7});
    let spec = json!({"op":"timeline"});
    let point = answer(std::slice::from_ref(&a), spec.clone());
    assert_eq!(point["time_ns"], 10);
    assert!(point["clock_id"].is_null());
    assert_eq!(answer(&[b], spec.clone())["clock_id"], "producer-local");
    assert_eq!(answer(std::slice::from_ref(&c), spec)["time_ns"], 7_000_000);
    assert_eq!(
        query(&[a], &json!({"interval":[10,11]})).unwrap()["included"],
        1
    );
    assert_eq!(
        query(&[c], &json!({"interval":[7000000,7000001]})).unwrap()["indeterminate"],
        1
    );
}

#[test]
fn complete_inline_counts_match_saved_counts() {
    let rows = [
        json!({"_row":"1","worker":2}),
        json!({"_row":"2","worker":2}),
    ];
    let spec = json!({"op":"count","group_by":"worker"});
    let live = query(&rows, &spec).unwrap();
    let saved = hunin_analysis::freeze(&rows, &spec).unwrap();
    assert_eq!(live["rows"], saved["rows"]);
    assert_eq!(live["rows"][0]["refs"], saved["inputs"]);
}
