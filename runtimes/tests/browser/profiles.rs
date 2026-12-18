use super::*;

#[test]
fn process_local_tables_clocks_and_unknown_metadata_remain_structured() {
    let mut input = synthetic_gecko();
    input["profile"]["customOptional"] = json!({"counter":u64::MAX});
    let extracted = browser::extract(&input, "browser", Limits::default(), None).unwrap();
    assert_eq!(extracted.streams.len(), 1);
    let stream = &extracted.streams[0].extraction;
    let sample = stream
        .records
        .iter()
        .find(|r| r.schema == "gecko.table-row" && r.payload["table"] == "samples")
        .unwrap();
    assert_eq!(sample.function.as_deref(), Some("resize"));
    assert_eq!(sample.time.as_ref().unwrap().start, 1234);
    assert_eq!(sample.payload["values"][1], json!(1.2345));
    assert!(stream.records.iter().any(|r| r.schema == "gecko.metadata"
        && r.payload["field"] == "customOptional"
        && r.payload["value"]["data"]["counter"] == u64::MAX));
}

#[test]
fn wrong_units_unknown_versions_bad_references_and_cycles_fail() {
    for mode in 0..4 {
        let mut input = synthetic_gecko();
        match mode {
            0 => input["profile"]["meta"]["version"] = json!(37),
            1 => input["profile"]["meta"]["sampleUnits"]["time"] = json!("ns"),
            2 => input["profile"]["threads"][0]["samples"]["data"][0][0] = json!(99),
            _ => input["profile"]["threads"][0]["stackTable"]["data"][0][0] = json!(0),
        }
        assert!(
            browser::extract(&input, "browser", Limits::default(), None).is_err(),
            "mode{mode}"
        );
    }
    let input = synthetic_gecko();
    let first = browser::extract(&input, "browser", Limits::default(), None).unwrap();
    let mut input = synthetic_gecko();
    input["profile"]["processes"] = json!([input["profile"].clone()]);
    let limit = Limits {
        max_records: first.collection.records.len() + first.streams[0].extraction.records.len() + 1,
        ..Limits::default()
    };
    assert!(
        browser::extract(&input, "browser", limit, None).is_err(),
        "the record budget is shared across process streams"
    );
}

#[test]
#[ignore = "requires HUNIN_BROWSER_RECORDING from an actual browser collector"]
fn actual_browser_profile_retains_function_source_and_all_typed_rows_after_input_removal() {
    let path = std::path::PathBuf::from(std::env::var("HUNIN_BROWSER_RECORDING").unwrap());
    let input_area = tempfile::tempdir().unwrap();
    let original = input_area.path().join("actual-input.json");
    std::fs::copy(path, &original).unwrap();
    let bytes = std::fs::read(&original).unwrap();
    let profile: Value = serde_json::from_slice(&bytes).unwrap();
    let extracted = browser::extract(&profile, "browser", Limits::default(), None).unwrap();
    assert!(
        extracted
            .streams
            .iter()
            .any(
                |s| s.extraction.records.iter().any(|r| r.function.as_deref()
                    == Some("resizePreview")
                    && r.location
                        .as_ref()
                        .is_some_and(|p| p.contains("browser-preview.js")))
            )
    );
    let data = tempfile::tempdir().unwrap();
    let p = Project::create(data.path(), "p").unwrap();
    let i = p.create_investigation("i", "browser", json!({})).unwrap();
    let run = p.create_run(&i, "r", json!({})).unwrap();
    let mut expected = Vec::new();
    for stream in extracted.streams {
        let source = p
            .register_source(
                &run,
                SourceDefinition {
                    id: stream.key.clone(),
                    target: None,
                    schemas: stream.extraction.schemas,
                    clocks: stream.extraction.clocks,
                    interpretation: format!("browser-{:?}", profile["kind"]),
                    metadata: stream.extraction.metadata,
                },
            )
            .unwrap();
        for (index, batch) in stream.extraction.records.chunks(128).enumerate() {
            source
                .append_batch(&format!("batch{index}"), batch)
                .unwrap();
        }
        source.close(json!({"complete":true})).unwrap();
        expected.push((stream.key, stream.extraction.records.len()));
    }
    std::fs::remove_file(original).unwrap();
    drop(p);
    let p = Project::open(data.path(), "p").unwrap();
    for (source, count) in expected {
        let mut query = Query::new(run.clone());
        query.source = Some(source);
        let mut cursor = None;
        let mut actual = 0;
        loop {
            let page = p
                .query(&query, QueryLimits::default(), cursor.as_ref())
                .unwrap();
            actual += page.records.len();
            match page.continuation {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        assert_eq!(actual, count);
    }
}

#[test]
fn sdk_reports_and_browser_streams_share_record_and_byte_limits() {
    let area = tempfile::tempdir().unwrap();
    let binary = std::env::current_exe().unwrap();
    let mut prepared = browser::prepare(
        browser::BrowserKind::Firefox,
        &binary,
        &binary,
        Some(&binary),
        &binary,
        area.path(),
    )
    .unwrap();
    prepared.sdk_output = true;
    let report = json!({
        "outcome":"completed",
        "output": {
            "version": 1, "duration_ns": 10, "events": [["counter","items",1,"count"]],
            "dropped": 0, "output": {"items": 1}
        }
    });
    std::fs::write(
        &prepared.profile_path,
        serde_json::to_vec(&synthetic_gecko()).unwrap(),
    )
    .unwrap();
    std::fs::write(&prepared.report_path, serde_json::to_vec(&report).unwrap()).unwrap();

    let result = prepared.extract("target", Limits::default()).unwrap();
    let records = result
        .collection
        .records
        .iter()
        .chain(
            result
                .streams
                .iter()
                .flat_map(|s| s.extraction.records.iter()),
        )
        .collect::<Vec<_>>();
    assert!(records.iter().any(|r| r.schema == "sdk.event"));
    assert!(records.len() > result.collection.records.len());
    let total_bytes: usize = records
        .iter()
        .map(|record| serde_json::to_vec(record).unwrap().len())
        .sum();
    let exact = Limits {
        max_records: records.len(),
        max_output_bytes: total_bytes,
        ..Limits::default()
    };
    prepared.extract("target", exact).unwrap();
    assert!(
        prepared
            .extract(
                "target",
                Limits {
                    max_records: records.len() - 1,
                    ..exact
                }
            )
            .is_err()
    );
    assert!(
        prepared
            .extract(
                "target",
                Limits {
                    max_output_bytes: total_bytes - 1,
                    ..exact
                }
            )
            .is_err()
    );
}
