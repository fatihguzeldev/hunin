use hunin_analysis::{decode, query};
use serde_json::json;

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
