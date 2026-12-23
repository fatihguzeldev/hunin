use hunin_analysis::{decode, query};
use serde_json::json;

#[test]
fn disputed_excluded_weight_does_not_hide_an_unaffected_stack() {
    let rows = [
        json!({"_origin":"a","stack":["A"],"value":2}),
        json!({"_origin":"b","stack":["B"],"value":5}),
        json!({"_origin":"b","stack":["B"],"value":9}),
    ];
    let mut request = json!({"op":"ranking","leaf":"A"});
    let events = query(&rows, &request).unwrap();
    assert_eq!(events["total"], 2);
    assert!(events["filtered_weight"].is_null());
    assert!(events["filtered_weight_reason"].is_string());
    request["population"] = json!("rows");
    assert_eq!(query(&rows, &request).unwrap()["filtered_weight"], 14);
}

#[test]
fn chromium_profile_chunks_recover_the_sampled_thread_and_clock() {
    let mut events = json!([
        {"name":"Profile","ph":"P","ts":7,"pid":3,"tid":8,"id":"0x1","args":{"data":{"startTime":3}}},
        {"name":"ProfileChunk","ph":"P","ts":8,"pid":3,"tid":9,"id":"0x1","args":{"data":{
            "cpuProfile":{"nodes":[{"id":1,"callFrame":{"functionName":"root"}},{"id":2,"parent":1,"callFrame":{"functionName":"work"}}],"samples":[1,2]},
            "timeDeltas":[2,3]}}},
        {"name":"ProfileChunk","ph":"P","ts":10,"pid":3,"tid":9,"id":"0x1","args":{"data":{
            "cpuProfile":{"samples":[2]},"timeDeltas":[1]}}}
    ]);
    let rows = decode("chromium-trace", &serde_json::to_vec(&events).unwrap()).unwrap();
    assert_eq!(rows[3]["worker"], 8);
    assert_eq!(rows[5]["trace_index"], 2);
    assert_eq!(rows[5]["time_ns"], 9000);
    let result = query(&rows, &json!({"op":"ranking","leaf":"work"})).unwrap();
    assert_eq!(result["total"], 2);
    assert_eq!(result["rows"][0]["inclusive"], 2);
    events[2]["args"]["data"]["timeDeltas"] = json!([]);
    let bad = decode("chromium-trace", &serde_json::to_vec(&events).unwrap()).unwrap();
    assert_eq!(bad.len(), 4);
    assert_eq!(bad[3]["lost"], true);
    assert_eq!(bad[2]["native"], events[2]);
}

#[test]
fn gecko_preserves_sample_positions_in_a_stable_call_tree_and_unknown_pcs() {
    let fixture = json!({"meta":{"version":36,"sampleUnits":{"time":"ms"}},"threads":[{
        "stringTable":["work (file:///source.js:1:4)[7]","0x10"],
        "stackTable":{"schema":{"prefix":0,"frame":1},"data":[[null,0],[null,1],[1,2]]},
        "frameTable":{"schema":{"location":0,"line":1,"innerWindowID":2},"data":[[0,1,4],[0,2,4],[1,null,0]]},
        "samples":{"schema":{"time":0,"stack":1},"data":[[1,0],[2,2]]}
    }]});
    let rows = decode("firefox-profiler", &serde_json::to_vec(&fixture).unwrap()).unwrap();
    let flat = query(&rows, &json!({"op":"ranking"})).unwrap();
    assert_eq!(flat["rows"][0]["inclusive"], 2);
    assert_eq!(flat["rows"][0]["self"], 1);
    assert_eq!(flat["unresolved"], 1);
    let paths = query(
        &rows,
        &json!({"op":"paths","anywhere":flat["rows"][0]["frame"]}),
    )
    .unwrap();
    assert_eq!(paths["rows"][1]["frame"]["address"], "0x10");
    assert_eq!(paths["rows"][1]["stack"][0], paths["rows"][0]["frame"]);
    assert_eq!(rows[3]["stack"][0]["line"], 2);
}

#[test]
fn rolling_stack_references_choose_the_recursive_leaf_and_preserve_loss() {
    let rows = [
        json!({"_recording":"one","_generation":"session","_origin":"a","stack":["a","a"],"weight":3}),
        json!({"_recording":"two","_generation":"session","_origin":"a","stack":["a","a"],"weight":3}),
        json!({"_recording":"two","_generation":"session","_origin":"b","stack":["a"],"weight":2}),
        json!({"kind":"loss","lost":true}),
    ];
    let flat = query(&rows, &json!({"op":"ranking"})).unwrap();
    assert_eq!(flat["rows"][0]["self"], 5);
    assert_eq!(flat["rows"][0]["refs"][0]["position"], 1);
    assert!(flat["lost"].is_null());
}

#[test]
fn stack_loss_survives_leaf_filters_but_prior_cumulative_misses_do_not_recur() {
    let rows = [
        json!({"time_ns":1,"stack":["hot"],"weight":3,"lost":true}),
        json!({"time_ns":4,"name":"unwind_incomplete","lost":true}),
        json!({"time_ns":8,"stack":["hot"],"weight":2,"truncated":true}),
        json!({"time_ns":13,"stack":["hot"],"weight":6,
               "sampling_missed_intervals":1,"sampling_last_gap":{"after_ns":8,"before_ns":12}}),
        json!({"time_ns":14,"_source":"unrelated","lost":true}),
    ];
    let mut spec = json!({"op":"ranking","leaf":"hot","interval":[0,8]});
    let unknown = query(&rows, &spec).unwrap();
    assert_eq!(unknown["total"], 3);
    assert!(unknown["lost"].is_null());
    assert_eq!(unknown["known_lost_weight"], 3);
    assert!(unknown["loss_ref"].is_object());
    spec["interval"] = json!([8, 11]);
    let clipped = query(&rows, &spec).unwrap();
    assert_eq!(clipped["total"], 2);
    assert_eq!(clipped["truncated_weight"], 2);
    assert!(clipped["lost"].is_null());
    spec["interval"] = json!([12, 15]);
    let later = query(&rows, &spec).unwrap();
    assert_eq!(later["total"], 6);
    assert_eq!(later["lost"], 0);
    spec["interval"] = json!([0, 4]);
    assert_eq!(query(&rows, &spec).unwrap()["lost"], 3);
    let summaries = [
        json!({"kind":"sample","stack":["hot"],"value":4,"_source":"linux.perf"}),
        json!({"name":"perf_summary","raw_ns":500,"loss_unknown":true,"_source":"linux.perf"}),
    ];
    let paths = query(&summaries, &json!({"op":"paths","anywhere":"hot"})).unwrap();
    assert!(paths["lost"].is_null());
    assert_eq!(paths["known_lost_weight"], 0);
    assert_eq!(paths["total"], 4);
}

#[test]
fn instruments_resolves_backtraces_within_one_authorized_original_before_filtering() {
    let xml = br#"<trace-query-result><node><schema name="syscall">
     <col><mnemonic>start</mnemonic></col><col><mnemonic>duration</mnemonic></col>
     <col><mnemonic>thread</mnemonic></col><col><mnemonic>made-runnable-by-thread</mnemonic></col>
     <col><mnemonic>backtrace</mnemonic></col><col><mnemonic>syscall-duration</mnemonic></col>
    </schema>
    <row><start-time>10</start-time><duration>2</duration><thread id="1"><tid>7</tid></thread>
        <thread id="2"><tid>17</tid></thread><tagged-backtrace id="3"><frame name="work"/></tagged-backtrace><duration>1</duration></row>
    <row><start-time>20</start-time><duration>3</duration><thread ref="1"/><thread ref="2"/>
        <tagged-backtrace ref="3"/><duration>1</duration></row></node></trace-query-result>"#;
    let mut rows = decode("instruments-xml", xml).unwrap();
    assert_eq!(rows[1]["worker"], 7);
    assert_eq!(rows[1]["end_ns"], 23);
    assert_eq!(rows[1]["dictionary"]["made-runnable-by-thread"], "2");
    assert!(rows[1].get("stack").is_none());
    let selection = json!({"op":"ranking","interval":[19,24],"leaf":"work"});
    let result = query(&rows, &selection).unwrap();
    assert_eq!(result["total"], 1);
    assert_eq!(result["rows"][0]["inclusive"], 1);
    assert_eq!(query(&rows, &json!({"op":"ranking"})).unwrap()["total"], 2);
    for row in &mut rows {
        for key in ["_artifact", "_recording", "_source", "_generation"] {
            row[key] = json!("same");
        }
    }
    assert_eq!(query(&rows, &selection).unwrap()["total"], 1);
    for key in ["_artifact", "_recording", "_source", "_generation"] {
        rows[1][key] = json!("other");
        let unavailable = query(&rows, &selection).unwrap();
        assert_eq!(unavailable["indeterminate"], 1);
        assert_eq!(unavailable["included"], 0);
        assert_eq!(unavailable["rows"], json!([]));
        assert!(query(&rows, &json!({"op":"ranking","population":"rows"})).is_err());
        rows[1][key] = json!("same");
    }
    rows.push(rows[0].clone());
    assert!(query(&rows, &selection).is_err());
}

#[test]
fn missing_instruments_samples_preserve_unresolved_weight() {
    let xml=br#"<trace-query-result><node><schema name="time-profile">
    <col><mnemonic>time</mnemonic></col><col><mnemonic>weight</mnemonic></col><col><mnemonic>stack</mnemonic></col></schema>
    <row><sample-time>23</sample-time><weight id="1">1000</weight><tagged-backtrace id="2"><frame name="leaf"/></tagged-backtrace></row>
    <row><sample-time>42</sample-time><weight ref="1"/><sentinel/></row></node></trace-query-result>"#;
    for schema in ["time-profile", "CountingModeSamples"] {
        let input = std::str::from_utf8(xml)
            .unwrap()
            .replace("time-profile", schema);
        let rows = decode("instruments-xml", input.as_bytes()).unwrap();
        let result = query(&rows, &json!({"op":"ranking"})).unwrap();
        assert_eq!(result["samples"], 2);
        assert_eq!(result["total"], 2000);
        assert_eq!(result["unresolved"], 1000);
    }
}

#[test]
fn masked_original_cannot_resolve_an_independent_stack_reference() {
    let rows = [
        json!({"_recording":"r","_source":"s","kind":"instruments.event","stack_ref":"1","stack":["callee"],"value":1}),
        json!({"_recording":"r","_source":"s","kind":"instruments.event","stack_ref":"1","value":1}),
    ];
    let filtered = query(&rows, &json!({"leaf":"callee"})).unwrap();
    assert_eq!(filtered["included"], 1);
    assert_eq!(filtered["indeterminate"], 1);
    assert!(query(&rows, &json!({"op":"ranking"})).is_err());
}

#[test]
fn stack_cost_and_focus_use_the_same_code_identity() {
    let mut frames = vec![
        json!({"id":null,"address":2,"name":"shared"}),
        json!({"id":null,"address":3,"name":"shared"}),
    ];
    for qualifier in [
        "module",
        "descriptor",
        "image_sha256",
        "execution_context",
        "script_hash",
        "generation",
        "mapping_generation",
    ] {
        for value in ["a", "b"] {
            frames.push(json!({"id":1,"name":"shared",(qualifier):value}));
        }
    }
    for (die, line) in [(2, 9), (2, 11), (3, 9)] {
        frames.push(json!({"id":1,"debug_sha256":"d","debug_die":die,"name":"shared","line":line}));
    }
    let rows: Vec<_> = frames
        .iter()
        .enumerate()
        .map(|(i, f)| json!({"stack":[format!("p{i}"),f],"value":1}))
        .collect();
    let flat = query(&rows, &json!({"op":"ranking"})).unwrap();
    let functions = flat["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["frame"]["name"] == "shared")
        .collect::<Vec<_>>();
    assert_eq!(functions.len(), frames.len() - 1);
    assert_eq!(functions[0]["self"], 2);
    assert!(query(&rows, &json!({"op":"callers","frame":"shared"})).is_err());
    for row in functions {
        let focus = &row["frame"];
        let edges = query(&rows, &json!({"op":"callers","frame":focus})).unwrap();
        assert_eq!(
            edges["rows"].as_array().unwrap().len() as u64,
            row["self"].as_u64().unwrap()
        );
        let selected = query(&rows, &json!({"op":"paths","leaf":focus})).unwrap();
        assert_eq!(selected["total"], row["self"]);
    }
}
