mod fixtures;
mod recordings {
    mod annotations;
    mod delivery;
    mod fields;
    mod paging;
    mod scale;

    use hunin_core::records::{Record, RecordTime};
    use serde_json::json;

    fn record(id: &str, count: u64) -> Record {
        Record {
            id: id.into(),
            schema: "measure".into(),
            schema_version: 1,
            subject: "target".into(),
            time: Some(RecordTime {
                clock: "clock-a".into(),
                start: 10,
                end: Some(20),
                uncertainty: 1,
            }),
            function: Some("preparePreview".into()),
            location: Some("fixture.rs:12".into()),
            operation: Some("preview".into()),
            payload: json!({"count":count,"extra":{"preserved":true}}),
        }
    }
}
