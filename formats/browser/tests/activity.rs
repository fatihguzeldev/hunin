use hunin_browser_formats::{chromium, firefox};
use serde_json::{json, to_vec};

#[test]
fn submissions_are_linked_only_to_explicit_surface_aggregation() {
    let a = 9_007_199_254_740_992_i64;
    let b = a + 1;
    let pipeline = |fields| {
        json!({"name":"Graphics.Pipeline","pid":31,"tid":5,
       "ts":11,"ph":"X","dur":9,"cat":"viz,benchmark,graphics.pipeline",
       "args":{"chrome_graphics_pipeline":fields}})
    };
    let emitted = [
        pipeline(json!({"step":"STEP_SUBMIT_COMPOSITOR_FRAME","surface_frame_trace_id":a})),
        pipeline(json!({"step":"STEP_RECEIVE_COMPOSITOR_FRAME","surface_frame_trace_id":b})),
        pipeline(
            json!({"step":"STEP_SURFACE_AGGREGATION","display_trace_id":-88,
            "aggregated_surface_frame_trace_ids":[a,b,b,0,1.25]}),
        ),
        pipeline(json!({"step":"STEP_FINISH_BUFFER_SWAP","display_trace_id":-88})),
        json!({"name":"PipelineReporter","cat":"cc,benchmark","ph":"b","ts":13,"args":{
           "frame_reporter":{"state":"STATE_DROPPED","surface_frame_trace_id":a}}}),
        json!({"name":"PipelineReporter","cat":"cc,benchmark","ph":"b","ts":15,"args":{
           "frame_reporter":{"state":"STATE_PRESENTED_ALL","surface_frame_trace_id":b}}}),
        json!({"name":"FramePresented","cat":"cc,benchmark","ph":"R","ts":30}),
    ];
    let rows = chromium(&to_vec(&emitted).unwrap()).unwrap();
    assert_eq!(rows[0]["frame_stage"], "submitted");
    assert_ne!(rows[0]["surface_frame"], rows[1]["surface_frame"]);
    assert_eq!(rows[2]["links"].as_array().unwrap().len(), 2);
    assert_eq!(rows[2]["links"][0]["from"]["surface_frame"], a.to_string());
    assert_eq!(rows[2]["links"][1]["from"]["surface_frame"], b.to_string());
    assert_eq!(rows[2]["links"][1]["to"]["display_frame"], "-88");
    assert_eq!(rows[2]["surface_links_unresolved"], 3);
    assert_eq!(rows[3]["frame_stage"], "swap finished");
    assert!(rows[3].get("frame_outcome").is_none());
    assert_eq!(rows[4]["frame_outcome"], "dropped");
    assert_eq!(rows[5]["frame_outcome"], "presented");
    assert_eq!(rows[5]["time_basis"], "report interval start");
    assert_eq!(rows[6]["browser_phase"], "presentation feedback");
    assert!(rows[6].get("surface_frame").is_none());
}

#[test]
fn names_of_application_marks_do_not_establish_native_work() {
    let marks = [
        "Paint",
        "MajorGC",
        "ResourceFinish",
        "FramePresented",
        "CommitLoad",
    ]
    .map(|name| {
        json!({"name":name,"ts":2,"cat":"blink.user_timing","ph":"I",
            "args":{"data":{"frame":"abc","requestId":"123.7"}}})
    });
    let rows = chromium(&to_vec(&marks).unwrap()).unwrap();
    assert_eq!(rows.len(), marks.len());
    assert!(
        rows.iter()
            .all(|r| r["browser_phase"] == "user timing" && r.get("document").is_none())
    );
}

#[test]
fn window_and_nursery_readings_keep_their_distinct_scopes() {
    let data = json!({"meta":{"version":36,"sampleUnits":{"time":"ms"}},"threads":[{
        "name":"GeckoMain","pid":10,"tid":24,"stringTable":["Styles","GCMinor","Reflow (sync)"],
        "markers":{"schema":{"name":0,"startTime":1,"endTime":2,"phase":3,"data":4},
            "data":[[0,1,2,1,{"type":"Styles","innerWindowID":17,"elementsStyled":0}],
              [1,2,3,1,{"type":"GCMinor","nursery":{"status":"complete","bytes_used":77}}],
              [1,3,4,1,{"type":"GCMinor","nursery":{"status":"nursery empty"}}],
              [2,4,5,1,{"type":"UserTiming"}]]},
        "samples":{"data":[]}}]});
    let rows = firefox(&to_vec(&data).unwrap()).unwrap();
    assert_eq!(rows[2]["context"], 17);
    assert_eq!(rows[2]["elements_styled"], 0);
    assert_eq!(rows[3]["browser_phase"], "gc");
    assert_eq!(rows[3]["nursery_used_bytes"], 77);
    assert_eq!(rows[3]["fields"]["nursery_used_bytes"]["additive"], false);
    assert!(rows[3].get("context").is_none());
    assert!(rows[4].get("nursery_used_bytes").is_none());
    assert_eq!(rows[5]["browser_phase"], "user timing");
}
