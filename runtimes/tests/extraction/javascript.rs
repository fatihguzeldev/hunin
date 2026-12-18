use hunin_runtimes::{Limits, v8};
use serde_json::json;

#[test]
fn v8_keeps_samples_edges_positions_and_unknown_source_fields() {
    let input = json!({
        "startTime": 1000, "endTime": 2000, "extraHeader": "retained",
        "nodes": [
            {"id":1,"callFrame":{"functionName":"(root)","scriptId":"0","url":"","lineNumber":-1,"columnNumber":-1},"children":[2]},
            {"id":2,"callFrame":{"functionName":"resize","scriptId":"7","url":"file:///image.js","lineNumber":12,"columnNumber":3},"hitCount":2,"positionTicks":[{"line":13,"ticks":2}],"futureField":true}
        ], "samples":[2,2], "timeDeltas":[100,200]
    });
    let extracted = v8::extract(
        &serde_json::to_vec(&input).unwrap(),
        "process:one",
        Limits::default(),
    )
    .unwrap();
    assert_eq!(
        extracted
            .records
            .iter()
            .filter(|r| r.schema == "v8.sample")
            .count(),
        2
    );
    let sample = extracted
        .records
        .iter()
        .find(|r| r.id == "sample:1")
        .unwrap();
    assert_eq!(sample.function.as_deref(), Some("resize"));
    assert_eq!(sample.time.as_ref().unwrap().start, 1300);
    let frame = extracted.records.iter().find(|r| r.id == "node:2").unwrap();
    assert_eq!(frame.payload["futureField"], true);
    assert!(extracted.records.iter().any(|r| r.schema == "v8.edge"));
    assert!(
        extracted
            .records
            .iter()
            .any(|r| r.schema == "v8.position-tick")
    );
    assert!(!extracted.warnings.is_empty());
}

#[test]
fn v8_projects_one_based_locations_without_signed_overflow() {
    let profile = json!({
        "startTime": 0, "endTime": 10,
        "nodes": [{
            "id": 1,
            "callFrame": {
                "functionName": "f", "scriptId": "1", "url": "f.js",
                "lineNumber": i64::MAX, "columnNumber": i64::MAX,
            }
        }],
        "samples": [1], "timeDeltas": [1],
    });
    let extraction = v8::extract(
        &serde_json::to_vec(&profile).unwrap(),
        "p",
        Limits::default(),
    )
    .unwrap();
    for kind in ["v8.node", "v8.sample"] {
        let row = extraction
            .records
            .iter()
            .find(|row| row.schema == kind)
            .unwrap();
        assert_eq!(
            row.location.as_deref(),
            Some("f.js:9223372036854775808:9223372036854775808")
        );
    }
}

#[test]
fn v8_rejects_missing_sample_nodes_and_cycles_and_mismatched_delta_counts() {
    let base = json!({"startTime":0,"endTime":1000,"nodes":[{"id":1,"callFrame":{"functionName":"f","scriptId":"1","url":"f.js","lineNumber":0,"columnNumber":0}}],"samples":[2],"timeDeltas":[100]});
    assert!(v8::extract(&serde_json::to_vec(&base).unwrap(), "p", Limits::default()).is_err());
    let mut cycle = base.clone();
    cycle["samples"] = json!([1]);
    cycle["nodes"][0]["children"] = json!([1]);
    assert!(v8::extract(&serde_json::to_vec(&cycle).unwrap(), "p", Limits::default()).is_err());
    let mut mismatch = base;
    mismatch["timeDeltas"] = json!([]);
    assert!(
        v8::extract(
            &serde_json::to_vec(&mismatch).unwrap(),
            "p",
            Limits::default()
        )
        .is_err()
    );
}

#[test]
fn v8_resolves_sparse_nodes_in_source_order_and_requires_a_single_tree() {
    let node = |id: u64, children: &[u64]| {
        json!({
            "id": id, "children": children,
            "callFrame": {
                "functionName": format!("f{id}"), "scriptId": "1", "url": "f.js",
                "lineNumber": 0, "columnNumber": 0,
            },
        })
    };
    let extract = |nodes: Vec<serde_json::Value>| {
        let input = json!({
            "startTime": 0, "endTime": 10,
            "nodes": nodes, "samples": [19, 5, 81], "timeDeltas": [1, 1, 1],
        });
        v8::extract(&serde_json::to_vec(&input).unwrap(), "p", Limits::default())
    };
    let tree = extract(vec![node(5, &[]), node(81, &[5, 19]), node(19, &[])]).unwrap();
    let functions: Vec<_> = tree
        .records
        .iter()
        .filter(|row| row.schema == "v8.sample")
        .map(|row| row.function.as_deref().unwrap())
        .collect();
    assert_eq!(functions, ["f19", "f5", "f81"]);
    for invalid in [
        vec![node(5, &[]), node(81, &[5, 19]), node(19, &[5])],
        vec![node(5, &[]), node(81, &[5, 19, 20]), node(19, &[])],
        vec![node(5, &[]), node(81, &[19]), node(19, &[81])],
        vec![node(5, &[]), node(81, &[19]), node(19, &[])],
        vec![
            node(5, &[]),
            node(81, &[5, 19]),
            node(19, &[]),
            node(5, &[]),
        ],
    ] {
        assert!(extract(invalid).is_err());
    }
}

#[test]
fn bun_fractional_profile_clock_stays_exact_in_payload_and_bounded_in_projection() {
    let input = json!({"startTime":1000.5,"endTime":1200.75,"nodes":[{"id":1,"callFrame":{"functionName":"resize","scriptId":"7","url":"fixture.js","lineNumber":0,"columnNumber":0}}],"samples":[1],"timeDeltas":[100]});
    let extraction = v8::extract(
        &serde_json::to_vec(&input).unwrap(),
        "bun",
        Limits::default(),
    )
    .unwrap();
    let header = extraction
        .records
        .iter()
        .find(|r| r.schema == "v8.profile")
        .unwrap();
    assert_eq!(header.payload["startTime"], 1000.5);
    assert_eq!(header.payload["endTime"], 1200.75);
    let sample = extraction
        .records
        .iter()
        .find(|r| r.schema == "v8.sample")
        .unwrap();
    assert_eq!(sample.time.as_ref().unwrap().start, 1100);
    assert_eq!(sample.time.as_ref().unwrap().uncertainty, 1);
}

#[test]
fn missing_v8_stream_is_incomplete_but_unprojected_native_clock_fields_are_retained() {
    let input = json!({"startTime":0,"endTime":10,"nodes":[{"id":1,"callFrame":{"functionName":"f","scriptId":"1","url":"f.js","lineNumber":0,"columnNumber":0}}]});
    let extraction =
        v8::extract(&serde_json::to_vec(&input).unwrap(), "p", Limits::default()).unwrap();
    assert!(!extraction.capture_complete);
}
