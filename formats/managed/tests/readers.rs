use serde_json::{Value, json};

fn profile() -> Value {
    json!({"format":"hunin-eventpipe-v1","traceevent":"4.0.0","runtime":"10.0.15","frequency":10000000,"origin_qpc":50,"events_lost":0,"source_binding":{"matched_pdb":true},"warnings":[],"future_header":{"retained":true},"frames":[{"id":1,"address":u64::MAX,"function":"Preview.Resize","module":"preview.dll","module_pdb":null,"token":100663297,"il_offset":12,"source_file":"Preview.cs","source_line":8,"source_mapping":"matched portable-pdb il sequence point","future_frame":42}],"stacks":[{"id":0,"frame":1,"caller":null}],"events":[{"id":7,"provider":"Microsoft-DotNETCore-SampleProfiler","name":"Thread/Sample","provider_guid":"00000000-0000-0000-0000-000000000001","event_id":1,"version":0,"activity":"00000000-0000-0000-0000-000000000000","related_activity":"00000000-0000-0000-0000-000000000000","process":42,"thread":43,"time_qpc":51,"time_ns":100,"uncertainty_ns":100,"stack":0,"payload":{"counter":u64::MAX},"future_event":"retained"}]})
}
use hunin_managed_formats::{eventpipe, jfr};

#[test]
fn eventpipe_counts_occurrences_not_type_ids() {
    let mut data = profile();
    data["events_lost"] = json!(3);
    let mut second = data["events"][0].clone();
    second["id"] = json!(8);
    data["events"].as_array_mut().unwrap().push(second);
    let rows = eventpipe(&serde_json::to_vec(&data).unwrap()).unwrap();
    assert_eq!(rows[2]["event_id"], 7);
    assert_eq!(rows[3]["event_id"], 8);
    assert_eq!(rows[2]["native"]["event_id"], rows[3]["native"]["event_id"]);
    assert_eq!(rows[2]["native"]["payload"]["counter"], u64::MAX);
    assert_eq!(rows[2]["time_qpc"], 51);
    assert_eq!(rows[2]["time_ns"], 100);
    assert_eq!(rows[2]["stack"][0]["file"], "Preview.cs");
    assert_eq!(rows[2]["stack"][0]["name"], "Preview.Resize");
    assert_eq!(rows.last().unwrap()["lost"], true);
    data["source_binding"]["matched_pdb"] = json!(false);
    let rows = eventpipe(&serde_json::to_vec(&data).unwrap()).unwrap();
    assert!(rows[2]["stack"][0].get("file").is_none());
}

#[test]
fn invalid_stack_or_clock_is_rejected() {
    for (path, value) in [
        ("/frequency", 0),
        ("/events/0/time_ns", 99),
        ("/events/0/uncertainty_ns", 1),
        ("/stacks/0/caller", 0),
        ("/stacks/0/frame", 8),
        ("/events/0/stack", 8),
    ] {
        let mut data = profile();
        *data.pointer_mut(path).unwrap() = json!(value);
        assert!(eventpipe(&serde_json::to_vec(&data).unwrap()).is_err());
    }
}

#[test]
fn jfr_overloads_preserve_method_identity_and_relative_frame_order() {
    let frame = |descriptor: &str| json!({"method":{"name":"work","type":{"name":"app/Worker"},"descriptor":descriptor},"lineNumber":42});
    let event = json!({"type":"jdk.ExecutionSample","values":{"startTime":"2026-12-03T20:51:43.585123416+03:00",
        "sampledThread":{"javaThreadId":4,"osThreadId":17},"stackTrace":{"truncated":true,"frames":[frame("(D)V"),frame("()V")]}}});
    let bytes = serde_json::to_vec(&json!({"recording":{"events":[event]}})).unwrap();
    let rows = jfr(&bytes).unwrap();
    assert_eq!(rows[1]["stack"][1]["descriptor"], "(D)V");
    assert_eq!(rows[1]["stack"][0]["name"], "app.Worker.work");
    assert_ne!(rows[1]["stack"][0]["id"], rows[1]["stack"][1]["id"]);
    assert_eq!(rows[1]["truncated"], true);
    assert_eq!(rows[1]["worker"], 4);
    assert_eq!(
        rows[1]["time_ns"].as_i64().unwrap() % 1_000_000_000,
        585_123_416
    );
}
