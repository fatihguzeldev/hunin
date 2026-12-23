use hunin_managed_formats::eventpipe;
use serde_json::{Value, json};

fn profile(events: &[(u64, u64, u64)]) -> Value {
    let mut rows = vec![];
    for (i, &(event, task, worker)) in events.iter().enumerate() {
        let name = match event {
            0 => "Thread/Sample",
            7 => "TaskScheduled/Send",
            8 => "TaskExecute/Start",
            9 => "TaskExecute/Stop",
            10 => "TaskWait/Send",
            11 => "TaskWait/Stop",
            12 => "AwaitTaskContinuationScheduled/Send",
            13 => "TaskWaitContinuationComplete",
            19 => "TaskWaitContinuationStarted",
            _ => unreachable!(),
        };
        let mut row = json!({"id":100+i, "event_id":event, "name":name,
            "process":42,"process_index":0,"thread":worker,"thread_index":worker+10,
            "time_ns":100*i,"time_qpc":100*i,"uncertainty_ns":1,
            "provider":"System.Threading.Tasks.TplEventSource",
            "provider_guid":"2e5dba47-a3d2-4d16-8ee0-6671ffdcd7b5",
            "payload":{"TaskID":task,"OriginatingTaskID":2}});
        if event == 0 {
            row["provider"] = json!("Microsoft-DotNETCore-SampleProfiler");
            row["provider_guid"] = json!("3c530d44-97ae-513a-1e6d-783e8f8e03a9");
            row["payload"] = json!({"Type":"Waiting"});
        } else if event == 12 {
            row["payload"] = json!({"ContinuationId":task,"OriginatingTaskID":2});
        }
        rows.push(row);
    }
    json!({"format":"hunin-eventpipe-v1","traceevent":"4.0.0","frequency":1000000000,
        "origin_qpc":0,"events_lost":0,"frames":[],"stacks":[],"events":rows})
}

fn decode(profile: &Value) -> Vec<Value> {
    eventpipe(&serde_json::to_vec(profile).unwrap()).unwrap()
}

#[test]
fn scheduling_has_its_own_actor_and_time_bounds() {
    let mut data = profile(&[(7, 3, 1), (8, 3, 2), (0, 0, 2), (9, 3, 2)]);
    data["events"][0]["payload"]["CreatingTaskID"] = json!(1);
    let rows = decode(&data);
    assert_eq!(rows[0]["creating_task"], 1);
    assert_eq!(rows[0]["originating_task"], 2);
    assert_eq!(rows[1]["scheduled_event"], 100);
    assert_eq!(rows[1]["schedule_to_start_ns"], 100);
    assert_eq!(rows[1]["schedule_to_start_uncertainty_ns"], 2);
    assert_eq!(rows[1]["scheduling_worker"], 1);
    assert_eq!(rows[2]["execution_task"], 3);
    assert_eq!(rows[2]["links"][0]["authority"], "derived");
    assert!(rows[2].get("task").is_none());
    assert_eq!(rows[3]["task_execution_elapsed_ns"], 200);
    assert_eq!(rows[3]["units"]["task_execution_elapsed_ns"], "ns");
    for (path, value) in [
        ("/events_lost", json!(1)),
        ("/events/1/process_index", json!(1)),
        ("/events/1/thread_index", Value::Null),
        ("/events/1/provider_guid", json!("other")),
        ("/events/1/event_id", json!(19)),
        ("/events/1/uncertainty_ns", json!(99)),
    ] {
        let mut altered = data.clone();
        *altered.pointer_mut(path).unwrap() = value;
        let rows = decode(&altered);
        assert_eq!(rows[0]["links"][0]["authority"], "observed");
        assert!(rows[1].get("scheduled_event").is_none(), "{path}");
        assert!(rows[2].get("execution_task").is_none(), "{path}");
    }
    let mut wrong = data.clone();
    wrong["events"][2]["provider_guid"] = json!("other");
    assert!(decode(&wrong)[2].get("execution_task").is_none());
    data["events"].as_array_mut().unwrap().swap(2, 3);
    let rows = decode(&data);
    assert!(rows[1].get("schedule_to_start_ns").is_none());
    assert!(rows[3].get("execution_task").is_none());
}

#[test]
fn inline_execution_returns_to_outer_task_and_missing_indices_break_the_match() {
    let mut data = profile(&[
        (8, 7, 2),
        (0, 0, 2),
        (8, 8, 2),
        (0, 0, 2),
        (0, 0, 1),
        (9, 8, 2),
        (0, 0, 2),
        (9, 7, 2),
        (0, 0, 2),
    ]);
    let tasks = |d: &Value| {
        decode(d)
            .iter()
            .filter(|r| r["kind"] == "eventpipe.sample")
            .map(|r| r["execution_task"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(json!(tasks(&data)), json!([7, 8, null, 7, null]));
    data["events"][3]["thread_index"] = json!(45);
    assert_eq!(json!(tasks(&data)), json!([7, null, null, 7, null]));
    data["events"][3]["thread_index"] = json!(12);
    for field in ["process_index", "thread_index"] {
        let mut missing = data.clone();
        for i in [2, 5] {
            missing["events"][i][field] = Value::Null;
        }
        assert!(tasks(&missing).iter().all(Value::is_null));
    }
    data["events"][5]["payload"]["TaskID"] = json!(7);
    assert!(tasks(&data).iter().all(Value::is_null));
}

#[test]
fn duplicate_ids_require_distinct_process_lifetimes() {
    let mut data = profile(&[
        (8, 3, 1),
        (0, 0, 1),
        (9, 3, 1),
        (8, 3, 1),
        (0, 0, 1),
        (9, 3, 1),
    ]);
    let rows = decode(&data);
    assert!(rows.iter().all(|r| r.get("execution_task").is_none()));
    assert!(
        rows.iter()
            .all(|r| r.get("task_execution_elapsed_ns").is_none())
    );
    for i in 3..6 {
        data["events"][i]["process_index"] = json!(1);
    }
    let rows = decode(&data);
    assert_eq!(rows[1]["task_start_event"], 100);
    assert_eq!(rows[4]["task_start_event"], 103);
    assert_ne!(rows[1]["context"], rows[4]["context"]);
}

#[test]
fn wait_targets_and_continuations_do_not_claim_thread_execution() {
    let mut data = profile(&[
        (10, 3, 1),
        (11, 3, 1),
        (13, 3, 1),
        (12, 9, 1),
        (19, 9, 2),
        (0, 0, 2),
        (13, 9, 2),
    ]);
    data["events"][0]["payload"]["Behavior"] = json!(1);
    let rows = decode(&data);
    assert_eq!(rows[0]["wait_behavior"], "synchronous");
    assert_eq!(rows[0]["awaited_task"], 3);
    assert_eq!(rows[1]["task_wait_elapsed_ns"], 100);
    assert!(rows[2].get("continuation_id").is_none());
    assert_eq!(rows[4]["continuation_id"], 9);
    assert_eq!(rows[4]["continuation_scheduled_event"], 103);
    assert!(rows.iter().all(|r| r.get("execution_task").is_none()));
    data["events"][0]["payload"]["Behavior"] = json!(2);
    data["events"][0]["payload"]["ContinueWithTaskID"] = json!(6);
    let rows = decode(&data);
    assert_eq!(rows[0]["continuation_task"], 6);
    assert!(rows[1].get("task_wait_elapsed_ns").is_none());
    data["events"][0]["payload"]["Behavior"] = json!(1);
    data["events"][1]["thread_index"] = json!(77);
    assert!(decode(&data)[1].get("task_wait_elapsed_ns").is_none());
}
