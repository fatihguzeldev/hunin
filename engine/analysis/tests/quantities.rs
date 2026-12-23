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
fn a_session_cannot_resolve_overlapping_deliveries_for_one_writer() {
    let mut reports = [
        json!({"_delivery":"a","_source":"s","session":"shared","producer":1,"value":4}),
        json!({"_delivery":"b","_source":"s","session":"shared","producer":1,"value":4}),
    ];
    let total = json!({"op":"total"});
    assert_eq!(query(&reports, &total).unwrap()["rows"], json!([]));
    reports[1]["producer"] = json!("1");
    assert_eq!(row(&reports, total.clone())["value"], 8);
    for event in &mut reports {
        event["_generation"] = json!("r1");
        event["event_id"] = json!(1);
    }
    assert_eq!(row(&reports, total.clone())["value"], 8);
    reports[1]["producer"] = json!(1);
    assert_eq!(row(&reports, total.clone())["value"], 4);
    reports[1]["_generation"] = json!("r2");
    assert_eq!(row(&reports, total.clone())["value"], 8);
    reports[0]["_recording"] = json!("a");
    reports[1]["_recording"] = json!("b");
    reports[1]["_generation"] = json!("r1");
    reports[0].as_object_mut().unwrap().remove("session");
    reports[1].as_object_mut().unwrap().remove("event_id");
    for _ in 0..2 {
        assert_eq!(query(&reports, &total).unwrap()["rows"], json!([]));
        reports.reverse();
    }
}

#[test]
fn same_clock_and_name_cannot_join_counters_from_different_writers() {
    let readings = [
        json!({"producer":7,"quantity":"cumulative","unit":"ns","name":"busy","time_ns":1,"value":0}),
        json!({"producer":"7","quantity":"cumulative","unit":"ns","name":"busy","time_ns":2,"value":5,"reset":true}),
        json!({"producer":7,"quantity":"cumulative","unit":"ns","name":"busy","time_ns":3,"value":10}),
    ];
    let mut spec = json!({"op":"change","continuous":true,"extended":true});
    assert!(query(&readings, &spec).is_err());
    spec["where"] = json!({"producer":7});
    assert_eq!(row(&readings, spec)["value"], 10);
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

#[test]
fn a_filtered_reset_or_drop_still_interrupts_the_counter() {
    let mut rows = [
        json!({"_row":"a","name":"work","worker":1,"time_ns":0,"value":100}),
        json!({"_row":"r","name":"work","worker":1,"time_ns":10,"value":105,"reset":true}),
        json!({"_row":"b","name":"work","worker":1,"time_ns":20,"value":110}),
    ];
    let spec = json!({"op":"rate","where":{"_row":["a","b"]},
                      "counter":{"continuous":true,"extended":true}});
    let interrupted = row(&rows, spec.clone());
    assert_eq!(interrupted["count"], 2);
    assert_eq!(interrupted["from"], 100);
    assert_eq!(interrupted["to"], 110);
    assert!(interrupted["rate"].is_null());
    assert!(interrupted["change"].is_null());
    assert_eq!(interrupted["continuity_refs"], json!([{"_row":"r"}]));
    rows[1]["worker"] = json!(2);
    assert_eq!(row(&rows, spec.clone())["change"], 10);
    rows[1]["worker"] = json!(1);
    rows[1]["reset"] = json!(false);
    rows[1]["time_ns"] = json!(21);
    rows[1]["value"] = json!(1);
    assert_eq!(row(&rows, spec.clone())["change"], 10);
    rows[1]["time_ns"] = json!(10);
    assert!(row(&rows, spec.clone())["change"].is_null());
    rows[1]["value"] = json!("bad");
    assert!(row(&rows, spec.clone())["change"].is_null());
    rows[1]["value"] = json!(105);
    rows[1]["continuous"] = Value::Null;
    assert!(row(&rows, spec.clone())["change"].is_null());
    rows[0]["uncertainty_ns"] = json!(2);
    rows[1]["time_ns"] = json!(-1);
    assert!(row(&rows, spec)["change"].is_null());
}

#[test]
fn a_group_cannot_erase_an_intermediate_wrap_or_conflicting_time_bound() {
    let mut rows = [
        json!({"phase":"a","time_ns":0,"value":100}),
        json!({"phase":"b","time_ns":10,"value":3}),
        json!({"phase":"b","time_ns":15,"value":73}),
        json!({"phase":"a","time_ns":20,"value":110}),
    ];
    let spec = json!({"op":"change","group_by":"phase",
                      "counter":{"continuous":true,"modulus":256,"max_increment":300}});
    let result = query(&rows, &spec).unwrap();
    assert_eq!(result["rows"][0]["change"], 266);
    assert_eq!(result["rows"][1]["change"], 70);
    rows[1]["time_bounds"] = json!([11, 12]);
    assert!(query(&rows, &spec).is_err());
}

#[test]
fn counts_survive_large_membership_and_references_page_the_same_selection() {
    let rows = (0..4000)
        .map(|n| json!({"_row":format!("row-{n:05}"),"worker":n%2}))
        .collect::<Vec<_>>();
    let spec = json!({"op":"count","where":{"worker":0},"max_bytes":190});
    let result = row(&rows, spec.clone());
    let included = result["refs"].as_array().unwrap().len();
    assert!(included > 0 && included < 2000);
    assert_eq!(result["omitted_count"], 2000 - included);
    assert_eq!(result["value"], 2000);
    assert!(hunin_analysis::freeze(&rows, &spec).is_err());
    let mut saved = spec.clone();
    saved.as_object_mut().unwrap().remove("max_bytes");
    let saved = hunin_analysis::freeze(&rows, &saved).unwrap();
    let inputs = &saved["inputs"];
    assert_eq!(inputs.as_array().unwrap().len(), 2000);
    assert_eq!(&saved["rows"][0]["refs"], inputs);
    let mut read = json!({"op":"references","where":{"worker":0},"limit":77,"max_bytes":1024});
    let mut collected = vec![];
    loop {
        let page = query(&rows, &read).unwrap();
        assert_eq!(page["total_rows"], 2000);
        collected.extend(page["rows"].as_array().unwrap().iter().cloned());
        if page["next_offset"].is_null() {
            break;
        }
        read["offset"] = page["next_offset"].clone();
    }
    assert_eq!(&Value::Array(collected), inputs);
    let groups = query(
        &rows,
        &json!({"op":"count","group_by":"worker","max_bytes":190}),
    )
    .unwrap();
    let first = &groups["rows"][0];
    assert_eq!(first["group"]["worker"], 0);
    assert_eq!(first["count"], 2000);
    let refs = query(
        &rows,
        &json!({"op":"references","group_by":"worker","limit":3}),
    )
    .unwrap();
    assert_eq!(
        refs["rows"][2],
        json!({"_row":"row-00004","group":{"worker":0}})
    );
}

#[test]
fn counting_more_than_sixteen_mib_of_references_needs_only_a_prefix() {
    let rows = vec![json!({"_row":"r".repeat(1024)}); 16_384];
    let result = row(&rows, json!({"op":"count"}));
    assert_eq!(result["count"], rows.len());
    let inline = result["refs"].as_array().unwrap().len();
    assert!(inline > 0 && inline < rows.len());
    assert_eq!(result["omitted_count"], rows.len() - inline);
    assert!(serde_json::to_vec(&result).unwrap().len() < 65536);
}

#[test]
fn counter_ratios_keep_independent_wrap_evidence_for_both_changes() {
    let mut rows = [
        json!({"_row":"a","time_ns":0,"work":100,"total":180,"units":{"work":"items","total":"items"}}),
        json!({"_row":"r","time_ns":10,"work":105,"total":190,"units":{"work":"items","total":"items"}}),
        json!({"_row":"b","time_ns":20,"work":110,"total":200,"units":{"work":"items","total":"items"}}),
    ];
    let mut spec = json!({"op":"ratio","field":"work","denominator":"total","where":{"_row":["a","b"]},
        "counter":{"modulus":256,"continuous":true},"denominator_counter":{"continuous":true,"extended":true}});
    let missing = row(&rows, spec.clone());
    assert!(missing["value"].is_null());
    assert_eq!(missing["numerator_change"]["reason"], "unknown wrap count");
    assert_eq!(missing["denominator"], 20);
    spec["counter"]["wraps"] = json!(1);
    let wrapped = row(&rows, spec.clone());
    assert_eq!(wrapped["numerator"], 266);
    assert_eq!(wrapped["value"], 13.3);
    spec["op"] = json!("share");
    spec["subset"] = json!(true);
    assert!(query(&rows, &spec).is_err());
    spec["counter"]["wraps"] = json!(0);
    assert_eq!(row(&rows, spec.clone())["value"], 0.5);
    rows[1]["total"] = json!(2);
    let dropped = row(&rows, spec.clone());
    assert_eq!(dropped["numerator"], 10);
    assert_eq!(
        dropped["denominator_change"]["reason"],
        "extended counter decreased"
    );
    assert!(dropped["value"].is_null());
    rows[1]["reset"] = json!("unknown");
    let reset = row(&rows, spec.clone());
    assert!(reset["value"].is_null());
    assert!(reset["numerator"].is_null());
    spec.as_object_mut().unwrap().remove("denominator_counter");
    assert!(query(&rows, &spec).is_err());
}

#[test]
fn grouped_hardware_changes_report_only_scheduled_work() {
    let mut rows = [
        json!({"provider":"perf_event_open","mode":"counting","kernel_event_id":1,
            "group_ids":{"cycles":1,"instructions":2},"group_values":{"cycles":10,"instructions":20},
            "enabled_ns":100,"running_ns":30,"time_ns":100}),
        json!({"provider":"perf_event_open","mode":"counting","kernel_event_id":1,
            "group_ids":{"cycles":1,"instructions":2},"group_values":{"cycles":10,"instructions":20},
            "enabled_ns":150,"running_ns":30,"time_ns":150}),
        json!({"provider":"perf_event_open","mode":"counting","kernel_event_id":1,
            "group_ids":{"cycles":1,"instructions":2},"group_values":{"cycles":30,"instructions":70},
            "enabled_ns":200,"running_ns":75,"time_ns":200}),
    ];
    let counters = json!({"continuous":true,"extended":true});
    let ratio = json!({"op":"ratio","field":"group_values.instructions","denominator":"group_values.cycles",
       "counter":counters,"denominator_counter":counters});
    let measured = row(&rows, ratio.clone());
    assert_eq!(measured["value"], 2.5);
    let span = &measured["numerator_change"]["scheduling"];
    assert_eq!(span["running_ns"], 45);
    assert_eq!(span["enabled_ns"], 100);
    assert_eq!(span["unscheduled_intervals"], 1);
    assert_eq!(span["multiplexed"], true);
    let mut impossible = rows.clone();
    for entry in &mut impossible {
        entry["running_ns"] = json!(entry["running_ns"].as_u64().unwrap() + 200);
    }
    assert!(row(&impossible, ratio.clone())["value"].is_null());
    let mut mixed = rows.clone();
    mixed[0]["mode"] = json!("sampling");
    assert!(row(&mixed, ratio.clone())["value"].is_null());
    let mut restricted = rows.clone();
    for entry in &mut restricted {
        entry["cpu_filter"] = json!(0);
    }
    let restricted_ratio = row(&restricted, ratio.clone());
    let span = &restricted_ratio["numerator_change"]["scheduling"];
    assert_eq!(span["cpu_filter"], 0);
    assert_eq!(span["multiplexed"], Value::Null);
    assert_eq!(span["unscheduled_ns"], 55);
    assert_eq!(restricted_ratio["value"], 2.5);
    restricted[1]["cpu_filter"] = json!(1);
    assert!(query(&restricted, &ratio).is_err());
    let idle = row(&rows[..2], ratio.clone());
    assert!(idle["numerator"].is_null());
    assert!(idle["denominator"].is_null());
    rows[1]["running_ns"] = json!(28);
    assert!(row(&rows, ratio.clone())["value"].is_null());
    rows[1]["running_ns"] = json!(30);
    rows[1]["group_ids"]["instructions"] = json!(5);
    assert!(query(&rows, &ratio).is_err());
}

#[test]
fn definitions_and_missing_fields_are_local_to_a_source_instance() {
    let rows = [
        json!({"_recording":"one","_source":"sdk","_generation":"a","t":0,"fields":{"t":{"unit":"ns","meaning":"wait"},"size":{"unit":"bytes","type":"integer"}}}),
        json!({"_recording":"one","_source":"sdk","_generation":"b","t":0,"fields":{"t":{"unit":"ns","meaning":"run"}}}),
        json!({"_recording":"two","_source":"sdk","_generation":"a","t":0,"fields":{"t":{"unit":"cycles","meaning":"run"}}}),
    ];
    let fields = query(&rows, &json!({"op":"fields"})).unwrap();
    let fields = fields["rows"].as_array().unwrap();
    let ts = fields
        .iter()
        .filter(|g| g["path"] == "t")
        .collect::<Vec<_>>();
    assert_eq!(ts.len(), 3);
    assert!(
        ts.iter()
            .all(|g| g["source_rows"] == 1 && g["present"] == 1 && g["absent"] == 0)
    );
    let size = fields.iter().find(|g| g["path"] == "size").unwrap();
    assert_eq!(size["recording"], "one");
    assert_eq!(size["generation"], "a");
    assert_eq!(size["absent"], 1);
    assert_eq!(size["declarations"][0]["type"], "integer");
    assert_eq!(
        row(&rows[..1], json!({"op":"count","group_by":"size"}))["group"],
        json!({})
    );
    let missing = row(&rows[..1], json!({"op":"total","field":"size"}));
    assert_eq!(missing["missing"], 1);
    assert_eq!(missing["unit"], "bytes");
    assert!(missing["value"].is_null());
    assert!(
        query(&rows[..2], &json!({"op":"total","field":"t"}))
            .unwrap_err()
            .to_string()
            .contains("meaning")
    );
    for group in [
        json!(["_source", "t"]),
        json!(["_source", "_generation", "t"]),
        json!(["_source", "_recording", "t"]),
    ] {
        assert!(query(&rows, &json!({"op":"count","group_by":group})).is_err());
    }
    let all = json!({"op":"count","group_by":["_recording","_source","_generation","t"]});
    assert_eq!(query(&rows, &all).unwrap()["total_rows"], 3);
    let one = json!({"where":{"and":[{"_recording":"one","_generation":"a"},{"t":{"unit":"ns","eq":0}}]}});
    assert_eq!(query(&rows, &one).unwrap()["included"], 1);
}

#[test]
fn exact_identity_matches_an_object_or_array_as_one_value() {
    let rows = [
        json!({"target":{"id":3,"birth":4},"context":[1,2]}),
        json!({"target":{"id":3,"birth":5},"context":[2,1]}),
        json!({"target":{"id":3},"context":1}),
    ];
    for filter in [
        json!({"target":{"eq":{"birth":4,"id":3}}}),
        json!({"context":{"eq":[1,2]}}),
    ] {
        let result = query(&rows, &json!({"where":filter})).unwrap();
        assert_eq!(result["rows"], json!([rows[0]]));
    }
    let alternatives = query(&rows, &json!({"where":{"context":[1,2]}})).unwrap();
    assert_eq!(alternatives["rows"], json!([rows[2]]));
}

#[test]
fn socket_counters_never_cross_a_cookie_or_namespace_change() {
    let sample = json!({"name":"socket_queue","scope":"socket","time_ns":1,
        "socket_cookie":21,"network_namespace":"net:[1]",
        "tcp_info":{"cumulative":{"tcpi_bytes_received":10}},
        "units":{"tcp_info":{"cumulative":{"tcpi_bytes_received":"bytes"}}}});
    let mut rows = [sample.clone(), sample];
    rows[1]["time_ns"] = json!(2);
    rows[1]["tcp_info"]["cumulative"]["tcpi_bytes_received"] = json!(17);
    let spec = json!({"op":"rate","field":"tcp_info.cumulative.tcpi_bytes_received","counter":{"continuous":true,"extended":true}});
    assert_eq!(row(&rows, spec.clone())["change"], 7);
    rows[1]["socket_cookie"] = json!(22);
    assert!(query(&rows, &spec).is_err());
    rows[1]["socket_cookie"] = json!(21);
    rows[1]["network_namespace"] = json!("net:[2]");
    assert!(query(&rows, &spec).is_err());
}

#[test]
fn macos_threads_cannot_share_a_counter_even_if_continuity_is_requested() {
    let mut rows = [
        json!({"kind":"metric","name":"thread_cpu_time","handle":17,"quantity":"cumulative","unit":"ns","value":100,"time_ns":1}),
        json!({"kind":"metric","name":"thread_cpu_time","handle":23,"quantity":"cumulative","unit":"ns","value":130,"time_ns":2}),
    ];
    let spec = json!({"op":"change","counter":{"continuous":true,"extended":true}});
    assert!(query(&rows, &spec).is_err());
    rows[1]["handle"] = json!(17);
    assert_eq!(row(&rows, spec)["change"], 30);
}
