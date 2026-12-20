use super::*;

#[test]
fn browser_input_failure_keeps_the_report_without_a_profile_or_elapsed_time() {
    let area = tempfile::tempdir().unwrap();
    let binary = std::env::current_exe().unwrap();
    let prepared = browser::prepare(
        browser::BrowserKind::Firefox,
        &binary,
        &binary,
        Some(&binary),
        &binary,
        area.path(),
    )
    .unwrap();
    std::fs::write(
        &prepared.profile_path,
        br#"{"kind":"firefox","notStarted":true}"#,
    )
    .unwrap();
    let mut report = json!({"outcome":"application_failed","applicationError":"no input","workStartNs":null,"workEndNs":null});
    std::fs::write(&prepared.report_path, report.to_string()).unwrap();
    let result = prepared.extract("target", Limits::default()).unwrap();
    assert!(!result.collection.capture_complete);
    assert!(result.streams.is_empty());
    assert_eq!(result.collection.records[0].payload, report);
    report["outcome"] = json!("completed");
    std::fs::write(&prepared.report_path, report.to_string()).unwrap();
    assert!(prepared.extract("target", Limits::default()).is_err());
}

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

pub(super) fn gecko_files(area: &std::path::Path) -> browser::PreparedBrowser {
    let binary = std::env::current_exe().unwrap();
    let prepared = browser::prepare(
        browser::BrowserKind::Firefox,
        &binary,
        &binary,
        Some(&binary),
        &binary,
        area,
    )
    .unwrap();
    std::fs::write(&prepared.report_path, br#"{"outcome":"completed"}"#).unwrap();
    prepared
}

fn gecko_manifest(prepared: &browser::PreparedBrowser) {
    let mut desc = json!({"kind":"firefox","scopeBindings":{"realms":{"realms":[]}}});
    super::seal(
        &mut desc,
        prepared.profile_path.parent().unwrap(),
        "gecko.json",
    );
    std::fs::write(&prepared.profile_path, desc.to_string()).unwrap();
}

#[test]
fn indexed_gecko_matches_inline_evidence_and_rejects_incomplete_exports() {
    let area = tempfile::tempdir().unwrap();
    let prepared = gecko_files(area.path());
    let path = area.path().join("gecko.json");
    let mut body = synthetic_gecko();
    body["profile"]["processes"] = json!([body["profile"].clone()]);
    body["profile"]["custom"] = json!({"raw":u64::MAX, "data":[1,2]});
    body["profile"]["pages"] = json!([{"url":"a"},{"url":"b"}]);
    body["profile"]["threads"][0]["custom"] = json!([1, 2, 3]);
    let bytes = serde_json::to_vec(&body["profile"]).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    gecko_manifest(&prepared);
    let expected = browser::extract(&body, "target", Limits::default(), None).unwrap();
    let mut actual = prepared.extract("target", Limits::profile()).unwrap();
    assert_eq!(actual.streams.len(), 2);
    for (original, indexed) in expected.streams.iter().zip(&mut actual.streams) {
        let mut rows = vec![];
        indexed
            .extraction
            .spill
            .as_mut()
            .unwrap()
            .visit(|row| {
                rows.push(row);
                Ok(())
            })
            .unwrap();
        assert_eq!(rows, original.extraction.records);
        assert!(indexed.extraction.records.is_empty());
    }
    std::fs::write(
        &path,
        body["profile"].to_string().replace("resize", "resizz"),
    )
    .unwrap();
    assert!(
        prepared
            .extract("target", Limits::profile())
            .err()
            .unwrap()
            .to_string()
            .contains("digest")
    );
    std::fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
    assert!(
        prepared
            .extract("target", Limits::profile())
            .err()
            .unwrap()
            .to_string()
            .contains("length")
    );
    gecko_manifest(&prepared);
    assert!(prepared.extract("target", Limits::profile()).is_err());
    body["profile"]["threads"][0]["stackTable"]["data"][0][0] = json!(0);
    std::fs::write(&path, body["profile"].to_string()).unwrap();
    gecko_manifest(&prepared);
    assert!(prepared.extract("target", Limits::profile()).is_err());
    std::fs::write(
        &prepared.profile_path,
        br#"{"kind":"firefox","profileFile":"../gecko.json"}"#,
    )
    .unwrap();
    assert!(prepared.extract("target", Limits::profile()).is_err());
}

#[test]
#[ignore = "large multi-process gecko extraction"]
fn gecko_large_profile() {
    use std::io::Write;
    let area = tempfile::tempdir().unwrap();
    let prepared = gecko_files(area.path());
    let path = area.path().join("gecko.json");
    // two collection records plus two processes, each with four metadata
    // rows, four schemas, one string, one frame, one stack and one sample.
    for expected in [99_999, 100_000, 100_001] {
        let mut body = synthetic_gecko();
        body["profile"]["processes"] = json!([body["profile"].clone()]);
        let field = if expected == 100_001 {
            &mut body["profile"]["pages"]
        } else {
            &mut body["profile"]["threads"][0]["stringTable"]
        };
        let dictionary = field.is_array();
        *field = json!("insert");
        let body = body["profile"].to_string();
        let (head, tail) = body.split_once("\"insert\"").unwrap();
        let mut out = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
        write!(out, "{head}[").unwrap();
        if dictionary {
            write!(out, r#""resize (file:///preview.js:3:2)[1]","#).unwrap();
        }
        for i in 0..expected - 26 {
            if i > 0 {
                out.write_all(b",").unwrap();
            }
            if dictionary {
                write!(out, r#""string-{i}""#).unwrap();
            } else {
                write!(
                    out,
                    r#"{{"url":"file:///generated-{i}.html","innerWindowID":{i}}}"#
                )
                .unwrap();
            }
        }
        write!(out, "]{tail}").unwrap();
        out.flush().unwrap();
        drop(out);
        gecko_manifest(&prepared);
        let capture = prepared.extract("target", Limits::profile()).unwrap();
        assert_eq!(capture.streams.len(), 2);
        assert_eq!(capture.collection.record_count(), 2);
        assert_eq!(capture.streams[1].extraction.record_count(), 12);
        assert_eq!(capture.streams[0].extraction.record_count(), expected - 14);
    }
    let mut out = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
    let mut body = synthetic_gecko();
    body["profile"]["processes"] = json!([body["profile"].clone()]);
    body["profile"]["threads"][0]["samples"]["data"] = json!("insert");
    let body = body["profile"].to_string();
    let (head, tail) = body.split_once("\"insert\"").unwrap();
    let count = std::env::var("HUNIN_GECKO_SCALE_ROWS")
        .map(|n| n.parse::<usize>().expect("positive gecko sample count"))
        .unwrap_or(100_001);
    assert!(count >= 100_001);
    write!(&mut out, "{head}[").unwrap();
    let padding = "x".repeat(if count >= 1_000_000 { 10 } else { 200 });
    for i in 0..count {
        if i > 0 {
            out.write_all(b",").unwrap();
        }
        write!(&mut out, r#"[0,{i},"{padding}"]"#).unwrap();
    }
    write!(&mut out, "]{tail}").unwrap();
    out.flush().unwrap();
    drop(out);
    gecko_manifest(&prepared);
    assert!(std::fs::metadata(&path).unwrap().len() > 16 * 1024 * 1024);
    let mut result = prepared.extract("target", Limits::profile()).unwrap();
    assert_eq!(result.streams.len(), 2);
    let mut bytes = 0;
    for (stream, expected) in result.streams.iter_mut().zip([count, 1]) {
        let mut observed = 0;
        let rows = &mut stream.extraction;
        assert!(rows.records.is_empty());
        rows.spill
            .as_mut()
            .unwrap()
            .visit(|row| {
                bytes += row.encoded_len().unwrap();
                if row.schema == "gecko.table-row" && row.payload["table"] == "samples" {
                    assert_eq!(row.payload["index"], observed);
                    assert_eq!(row.function.as_deref(), Some("resize"));
                    observed += 1;
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(observed, expected);
    }
    assert!(bytes > 64 * 1024 * 1024);
}
