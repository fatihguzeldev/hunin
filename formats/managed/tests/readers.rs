use serde_json::{Value, json};

fn profile() -> Value {
    json!({"format":"hunin-eventpipe-v1","traceevent":"4.0.0","runtime":"10.0.15","frequency":10000000,"origin_qpc":50,"events_lost":0,"source_binding":{"matched_pdb":true,"inputs":[{"id":"pdb1"}]},"warnings":[],"future_header":{"retained":true},"frames":[{"id":1,"address":u64::MAX,"function":"Preview.Resize","module":"preview.dll","module_pdb":"pdb1","module_pdb_age":1,"token":100663297,"il_offset":12,"source_file":"Preview.cs","source_line":8,"source_mapping":"matched portable-pdb il sequence point","future_frame":42}],"stacks":[{"id":0,"frame":1,"caller":null}],"events":[{"id":7,"provider":"Microsoft-DotNETCore-SampleProfiler","name":"Thread/Sample","provider_guid":"00000000-0000-0000-0000-000000000001","event_id":1,"version":0,"activity":"00000000-0000-0000-0000-000000000000","related_activity":"00000000-0000-0000-0000-000000000000","process":42,"process_index":1,"thread":43,"time_qpc":51,"time_ns":100,"uncertainty_ns":100,"stack":0,"payload":{"counter":u64::MAX},"future_event":"retained"}]})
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
    for (path, replacement) in [
        ("/source_binding/matched_pdb", json!(false)),
        ("/source_binding/inputs", Value::Null),
        (
            "/source_binding/inputs",
            json!([{"id":"pdb1"},{"id":"pdb1"}]),
        ),
        ("/frames/0/module_pdb", Value::Null),
        ("/frames/0/module_pdb_age", json!(2)),
        ("/frames/0/il_offset", json!(-1)),
        ("/frames/0/token", json!(0x0600_0000)),
        ("/frames/0/token", json!(0x0400_0001)),
    ] {
        let mut bad = data.clone();
        *bad.pointer_mut(path).unwrap() = replacement;
        let rows = eventpipe(&serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(rows[2]["stack"][0].get("file").is_none());
        assert_eq!(rows[0]["native"]["source_file"], "Preview.cs");
    }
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

#[test]
fn jfr_virtual_threads_and_failed_cpu_samples_do_not_invent_a_carrier_or_stack() {
    let worker = json!({"javaThreadId":7,"osThreadId":0,"virtual":true});
    let carrier = json!({"javaThreadId":11,"osThreadId":404});
    let bytes = serde_json::to_vec(&json!({"recording":{"events":[
        {"type":"jdk.VirtualThreadStart","values":{"javaThreadId":7,"eventThread":carrier}},
        {"type":"jdk.VirtualThreadPinned","values":{"eventThread":worker,"carrierThread":carrier,
          "startTime":"2026-12-03T20:51:43Z","duration":"PT0.2S","blockingOperation":"park"}},
        {"type":"jdk.CPUTimeSample","values":{"startTime":"2026-12-03T20:51:43Z",
          "eventThread":worker,"failed":true,"biased":true,"samplingPeriod":"PT0.002S"}},
        {"type":"jdk.CPUTimeSamplesLost","values":{"eventThread":worker,"startTime":"2026-12-03T20:51:43Z","lostSamples":9}},
        {"type":"jdk.VirtualThreadSubmitFailed","values":{"eventThread":carrier,"javaThreadId":8}},
        {"type":"jdk.VirtualThreadEnd","values":{"javaThreadId":7}},
        {"type":"jdk.DataLoss","values":{"amount":100,"total":300}},
    ]}}))
    .unwrap();
    let rows = jfr(&bytes).unwrap();
    for row in [&rows[1], &rows[2], &rows[3], &rows[4], &rows[6]] {
        assert_eq!(row["worker"], 7);
        assert!(row["os_thread"].is_null());
        assert_eq!(row["virtual"], true);
    }
    assert_eq!(rows[2]["links"][0]["from"]["worker"], 11);
    assert_eq!(rows[2]["links"][0]["to"]["worker"], 7);
    assert_eq!(rows[2]["pinned_ns"], 200_000_000);
    assert_eq!(rows[3]["kind"], "jfr.sample");
    assert_eq!(rows[3]["stack"], json!([]));
    assert_eq!(rows[3]["sample_failed"], true);
    assert_eq!(rows[3]["value"], 1);
    assert_eq!(rows[3]["sampling_period_ns"], 2_000_000);
    assert_eq!(rows[3]["safepoint_biased"], true);
    assert_eq!(rows[4]["lost"], true);
    assert_eq!(rows[4]["lost_samples"], 9);
    assert_eq!(rows[4]["units"]["lost_samples"], "count");
    assert_eq!(rows[4]["units"]["time_ns"], "ns");
    assert_eq!(rows[5]["worker"], 11);
    assert_eq!(rows[5]["submitted_thread"], 8);
    assert_eq!(rows[7]["lost_bytes"], 100);
}

fn managed_events(items: &[(&str, Value)]) -> Value {
    let mut data = profile();
    data["frames"][0]["address"] = json!(0x1004);
    data["frames"][0]["module_pdb"] = json!("pdb1");
    let sample = data["events"][0].clone();
    let mut events = Vec::new();
    for (i, (name, payload)) in items.iter().enumerate() {
        let mut event = sample.clone();
        event["id"] = json!(i);
        event["time_qpc"] = json!(50 + i);
        event["time_ns"] = json!(100 * i);
        if *name != "sample" {
            event["stack"] = Value::Null;
            event["name"] = json!(name);
            event["provider"] = json!("Microsoft-Windows-DotNETRuntime");
            event["payload"] = payload.clone();
            event["payload"]["ClrInstanceID"] = json!(7);
        }
        events.push(event);
    }
    data["events"] = json!(events);
    data
}

#[test]
fn code_versions_follow_load_and_unload_not_address_or_method_name() {
    let module = json!({"ModuleID":1,"ManagedPdbSignature":"pdb1"});
    let method = json!({"ModuleID":1,"MethodID":7,"MethodToken":100663297,"MethodStartAddress":0x1000,"MethodSize":16,"ReJITID":2});
    let mut stale = method.clone();
    stale["MethodID"] = json!(22);
    let mut data = managed_events(&[
        ("Loader/ModuleLoad", module.clone()),
        ("Method/LoadVerbose", method.clone()),
        ("sample", json!({})),
        ("Loader/ModuleUnload", module.clone()),
        ("sample", json!({})),
        ("Loader/ModuleLoad", module),
        ("Method/LoadVerbose", method.clone()),
        ("Method/UnloadVerbose", stale),
        ("sample", json!({})),
        ("Method/UnloadVerbose", method.clone()),
        ("sample", json!({})),
        ("Method/LoadVerbose", method.clone()),
        ("Method/LoadVerbose", method),
        ("sample", json!({})),
    ]);
    let versions = |data: &Value| {
        eventpipe(&serde_json::to_vec(data).unwrap())
            .unwrap()
            .into_iter()
            .filter(|r| r["kind"] == "eventpipe.sample")
            .map(|r| r["stack"][0]["generation"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(json!(versions(&data)), json!([1, null, 6, null, null]));
    for index in [json!(9), Value::Null] {
        let mut unrelated = data.clone();
        unrelated["events"][2]["process_index"] = index;
        assert!(versions(&unrelated)[0].is_null());
    }
    let mut broken = data.clone();
    broken["events"][3]["process_index"] = Value::Null;
    assert!(versions(&broken)[1].is_null());
    data["events_lost"] = json!(1);
    assert!(versions(&data).iter().all(Value::is_null));
    data["events_lost"] = json!(0);
    data["frames"][0]["module_pdb"] = json!("different");
    assert!(versions(&data).iter().all(Value::is_null));
}

#[test]
fn only_unbroken_gc_suspension_boundaries_can_measure_a_pause() {
    let mut data = managed_events(&[
        ("GC/SuspendEEStart", json!({"Reason":1})),
        ("GC/SuspendEEStop", json!({})),
        ("GC/Start", json!({"Count":42,"Reason":1})),
        ("GC/Stop", json!({"Count":42})),
        ("GC/RestartEEStart", json!({})),
        (
            "GC/AllocationTick",
            json!({"AllocationAmount64":200000,"ObjectSize":64}),
        ),
    ]);
    let decode = |d: &Value| eventpipe(&serde_json::to_vec(d).unwrap()).unwrap();
    let rows = decode(&data);
    assert_eq!(rows[6]["pause_ns"], 300);
    assert_eq!(rows[6]["suspended_event"], 1);
    assert!(rows[5].get("pause_ns").is_none());
    assert_eq!(rows[7]["sample_weight_bytes"], 200000);
    assert_eq!(rows[7]["trigger_object_bytes"], 64);
    assert_eq!(rows[7]["units"]["sample_weight_bytes"], "bytes");
    for (path, value) in [
        ("/events/0/payload/Reason", json!(0)),
        ("/events/1/name", json!("GC/Start")),
        ("/events/1/process", json!(13)),
        ("/events/1/process_index", json!(999)),
        ("/events/1/process_index", Value::Null),
        ("/events/1/payload/ClrInstanceID", json!(33)),
        ("/events_lost", json!(2)),
        ("/events/2/name", json!("GC/SuspendEEStart")),
    ] {
        let mut missing = data.clone();
        *missing.pointer_mut(path).unwrap() = value;
        assert!(decode(&missing)[6].get("pause_ns").is_none());
    }
    let mut broken = data.clone();
    broken["events"][2]["name"] = json!("GC/RestartEEStop");
    broken["events"][2]["process_index"] = Value::Null;
    assert!(decode(&broken)[6].get("pause_ns").is_none());
    data["events"][1]["time_ns"] = json!(0);
    data["events"][1]["time_qpc"] = json!(50);
    assert!(decode(&data)[6].get("pause_ns").is_none());
}

#[test]
fn task_and_source_claims_require_matching_provider_and_pdb() {
    let mut data = managed_events(&[
        (
            "TaskScheduled/Send",
            json!({"TaskID":17,"OriginatingTaskID":2}),
        ),
        ("sample", json!({})),
    ]);
    data["source_binding"]["inputs"] = json!([{"id":"wrong"}]);
    data["frames"][0]["module_pdb_age"] = json!(1);
    let decode = |d: &Value| eventpipe(&serde_json::to_vec(d).unwrap()).unwrap();
    let rows = decode(&data);
    assert!(rows[2].get("task").is_none());
    assert!(rows[3]["stack"][0].get("file").is_none());
    data["events"][0]["provider"] = json!("System.Threading.Tasks.TplEventSource");
    data["events"][0]["provider_guid"] = json!("2e5dba47-a3d2-4d16-8ee0-6671ffdcd7b5");
    data["events"][0]["event_id"] = json!(7);
    data["source_binding"]["inputs"][0]["id"] = json!("pdb1");
    let rows = decode(&data);
    assert_eq!(rows[2]["links"][0]["from"]["task"], 2);
    assert_eq!(rows[2]["links"][1]["from"]["worker"], 43);
    assert_eq!(rows[2]["task"], 17);
    assert_eq!(rows[3]["stack"][0]["line"], 8);
    assert!(rows[3]["truncated"].is_null());
}

#[test]
fn jfr_preserves_pause_scope_weights_and_exact_boundaries() {
    let start = "2026-12-03T20:51:43.585123416+03:00";
    let data = json!({"recording":{"events":[
        {"type":"jdk.GarbageCollection","values":{"startTime":start,"duration":"PT1H2M3.000000001S","gcId":0,"sumOfPauses":"PT0.5S"}},
        {"type":"jdk.GCPhasePause","values":{"startTime":start,"duration":"PT0.000000019S","gcId":0}},
        {"type":"jdk.GCPhaseConcurrent","values":{"startTime":start,"duration":"PT3S","gcId":0}},
        {"type":"jdk.ThreadStart","values":{"startTime":start,"thread":{"javaThreadId":7,"osThreadId":23},"parentThread":{"javaThreadId":5}}},
        {"type":"jdk.ObjectAllocationSample","values":{"startTime":start,"weight":102400,"objectClass":{"name":"[B"},"stackTrace":{"truncated":true,"frames":[]}}},
        {"type":"jdk.FileRead","values":{"startTime":start,"duration":"PT0S","bytesRead":7,"path":"example"}},
        {"type":"jdk.DataLoss","values":{"startTime":start,"amount":23}}
    ]}});
    let rows = jfr(&serde_json::to_vec(&data).unwrap()).unwrap();
    assert_eq!(rows[1]["duration_ns"], 3_723_000_000_001u64);
    assert_eq!(rows[1]["reported_pause_total_ns"], 500_000_000);
    assert!(rows[1].get("pause_ns").is_none());
    assert_eq!(rows[2]["pause_ns"], 19);
    assert_eq!(
        rows[2]["end_ns"].as_u64().unwrap() - rows[2]["time_ns"].as_u64().unwrap(),
        19
    );
    assert!(rows[3].get("pause_ns").is_none());
    assert_eq!(rows[4]["links"][0]["from"]["worker"], 5);
    assert_eq!(rows[4]["os_thread"], 23);
    assert_eq!(rows[5]["truncated"], true);
    assert!(rows[5].get("stack").is_none());
    assert_eq!(rows[5]["sample_weight_bytes"], 102400);
    assert_eq!(rows[6]["application_bytes"], 7);
    assert_eq!(rows[6]["units"]["application_bytes"], "bytes");
    assert_eq!(rows[7]["lost"], true);
    for duration in [
        "PT",
        "PT1.1M",
        "PT1.0000000001S",
        "PT9999999999999999H",
        "PT-1S",
        "PT2S1M",
    ] {
        let mut invalid = data.clone();
        invalid["recording"]["events"][0]["values"]["duration"] = json!(duration);
        assert!(jfr(&serde_json::to_vec(&invalid).unwrap()).is_err());
    }
}
