use hunin_browser_formats::{bind_script, chromium, firefox};
use serde_json::json;

#[test]
fn gecko_keeps_window_script_and_sample_positions_across_threads() {
    let thread = json!({
        "name":"DOM Worker","tid":12,"pid":1,
        "stringTable":["work (http://localhost/job/probe.js:2:6)[9]", "Timer"],
        "markers":{"schema":{"name":0,"startTime":1,"endTime":2,"phase":3,"data":4},
            "data":[[1,0.1,0.4,1,{"type":"timer","innerWindowID":7,"extra":true}],[1,0,8,3]]},
        "stackTable":{"schema":{"prefix":0,"frame":1},"data":[[null,0]]},
        "frameTable":{"schema":{"location":0,"line":1,"innerWindowID":2},"data":[[0,3,7]]},
        "samples":{"schema":{"time":0,"stack":1},"data":[[0.2,0]]}
    });
    let input = json!({"meta":{"version":36,"sampleUnits":{"time":"ms"}},
        "pages":[{"tabID":8,"innerWindowID":7,"embedderInnerWindowID":6}],
        "threads":[thread]});
    let mut rows = firefox(&serde_json::to_vec(&input).unwrap()).unwrap();
    assert_eq!(rows[1]["parent_context"], 6);
    assert_eq!(rows[2]["native"]["markers"]["data"][0][4]["extra"], true);
    assert_eq!(rows[3]["start_ns"], 100_000);
    assert_eq!(rows[3]["end_ns"], 400_000);
    assert_eq!(rows[4]["time_ns"], 8_000_000);
    assert_eq!(rows[5]["context"], 7);
    assert_eq!(rows[5]["stack"][0]["line"], 3);
    let mut script = json!({"source":"\nfunction work() {}","url":"http://localhost/job/probe.js","javascript_file":"probe.js",
      "sha256":"0db9b345e78673661a8bcd9cb3b235381c5c7eda78635d85dd669c3f6e2f383c"});
    let mut wrong = rows.clone();
    script["source"] = json!("changed");
    bind_script(&mut wrong, &script).unwrap();
    assert!(wrong[5]["stack"][0].get("original").is_none());
    assert_eq!(wrong[6]["reason"], "script digest mismatch");
    script["source"] = json!("\nfunction work() {}");
    bind_script(&mut rows, &script).unwrap();
    assert_eq!(
        rows[5]["stack"][0]["original"],
        json!({"file":"probe.js","lineNumber":1,"columnNumber":5})
    );
    assert_eq!(rows[5]["stack"][0]["name"], "work");
}

#[test]
fn commits_in_a_reused_chromium_frame_are_separate_documents() {
    let mut data = json!({"pid":1,"tid":3,"name":"CommitLoad","ph":"X","ts":7,"dur":2,
        "args":{"data":{"frame":"abc","page":"tab","url":"about:blank"}}});
    let prior = data.clone();
    data["ts"] = json!(12);
    let worker = json!({"pid":1,"tid":4,"name":"TracingSessionIdForWorker","ph":"I","ts":14,
        "args":{"data":{"frame":"abc","workerId":"dedicated","workerThreadId":4}}});
    let rows = chromium(&serde_json::to_vec(&[prior, data, worker]).unwrap()).unwrap();
    assert_eq!(rows[0]["frame"], rows[1]["frame"]);
    assert_ne!(rows[0]["document"], rows[1]["document"]);
    assert_eq!(rows[2]["worker_id"], "dedicated");
    assert_eq!(rows[2]["time_ns"], 14_000);
}
