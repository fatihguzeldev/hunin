use hunin_runtimes::Limits;
use serde_json::json;

#[test]
fn source_reported_ruby_and_jfr_buffer_loss_is_explicit() {
    let ruby = json!({"runtime":"ruby","version":"4.0.9","events":[],"lost_events":3});
    let extracted = hunin_runtimes::ruby::extract(
        &serde_json::to_vec(&ruby).unwrap(),
        "ruby",
        Limits::default(),
    )
    .unwrap();
    assert!(!extracted.capture_complete);
    assert_eq!(extracted.records[0].payload["lost_events"], 3);
    let jfr = json!({"runtime":"hotspot","version":"25.0.5+8","samples":[],"period_ns":10000000,"lost_samples":2});
    let extracted =
        hunin_runtimes::jfr::extract(&serde_json::to_vec(&jfr).unwrap(), "jvm", Limits::default())
            .unwrap();
    assert!(!extracted.capture_complete);
    assert_eq!(extracted.records[0].payload["lost_samples"], 2);
}

#[test]
fn jfr_stack_truncation_and_native_loss_are_incomplete_without_erasing_available_samples() {
    let profile = json!({"runtime":"hotspot","version":"25.0.5+8","samples":[{"timestamp_ns":1,"state":"STATE_RUNNABLE","truncated":true,"frames":[]}],"period_ns":10000000,"lost_samples":0,"unsupported_event_types":{"jdk.DataLoss":1}});
    let extracted = hunin_runtimes::jfr::extract(
        &serde_json::to_vec(&profile).unwrap(),
        "jvm",
        Limits::default(),
    )
    .unwrap();
    assert!(!extracted.capture_complete);
    assert_eq!(
        extracted
            .records
            .iter()
            .filter(|r| r.schema == "jfr.sample")
            .count(),
        1
    );
    assert_eq!(
        extracted.records.last().unwrap().payload["unsupported_event_types"]["jdk.DataLoss"],
        1
    );
    assert_eq!(extracted.warnings.len(), 2);
}
