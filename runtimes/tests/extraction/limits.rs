use hunin_runtimes::{Limits, python, v8};
use serde_json::json;

#[test]
fn extractor_enforces_input_and_record_budgets() {
    let limits = Limits {
        max_input_bytes: 2,
        ..Limits::default()
    };
    assert!(v8::extract(b"{} ", "p", limits).is_err());
    let input = json!({"runtime":"cpython","version":"3.14.6","functions":[]});
    let limits = Limits {
        max_records: 0,
        ..Limits::default()
    };
    assert!(python::extract(&serde_json::to_vec(&input).unwrap(), "p", limits).is_err());
}

#[test]
fn repeated_long_frame_projections_count_toward_the_entire_record_byte_budget() {
    let name = "n".repeat(12_000);
    let url = format!("file:///{}.js", "p".repeat(12_000));
    let input = json!({"startTime":0,"endTime":1000,"nodes":[{"id":1,"callFrame":{"functionName":name,"scriptId":"1","url":url,"lineNumber":0,"columnNumber":0}}],"samples":[1,1,1,1,1,1,1,1],"timeDeltas":[10,10,10,10,10,10,10,10]});
    let bytes = serde_json::to_vec(&input).unwrap();
    let limits = Limits {
        max_output_bytes: 100_000,
        ..Limits::default()
    };
    let error = v8::extract(&bytes, "long-frame", limits).unwrap_err();
    assert!(error.to_string().contains("byte budget"));
    let successful = v8::extract(
        &bytes,
        "long-frame",
        Limits {
            max_output_bytes: 400_000,
            ..Limits::default()
        },
    )
    .unwrap();
    let serialized = successful
        .records
        .iter()
        .map(|r| serde_json::to_vec(r).unwrap().len())
        .sum::<usize>();
    assert!(serialized > 100_000);
    assert!(serialized <= 400_000);
}

#[test]
fn an_individual_retained_record_cannot_exceed_the_core_record_boundary() {
    let input = json!({"startTime":0,"endTime":10,"nodes":[{"id":1,"callFrame":{"functionName":"f","scriptId":"1","url":"f.js","lineNumber":0,"columnNumber":0},"future":vec![0;600_000]}],"samples":[1],"timeDeltas":[1]});
    let error =
        v8::extract(&serde_json::to_vec(&input).unwrap(), "p", Limits::default()).unwrap_err();
    assert!(error.to_string().contains("1 MiB"));
}

#[test]
fn prepared_profile_digest_covers_exact_bytes_and_keeps_the_last_report_visible() {
    use hunin_core::execution::PreparedLaunch;
    use hunin_runtimes::{PreparedRuntime, RuntimeKind};
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let p = PreparedRuntime {
        sdk_output: false,
        artifact_lease: None,
        cache_status: None,
        compiled_source_sha256: None,
        launch: PreparedLaunch {
            program: "node".into(),
            directory: dir.path().into(),
            args: vec![],
            environment: Default::default(),
            stdout_limit: 0,
        },
        profile_path: dir.path().join("profile"),
        report_path: dir.path().join("report"),
        kind: RuntimeKind::Node,
    };
    let raw = format!(
        "{}\n   ",
        json!({
            "startTime":0, "endTime":512,
            "nodes":[{"id":1,"callFrame":{"functionName":"f","scriptId":"1","url":"f.js","lineNumber":0,"columnNumber":0}}],
            "samples":vec![1;512], "timeDeltas":vec![1;512]
        })
    );
    std::fs::write(&p.profile_path, &raw).unwrap();
    std::fs::write(
        &p.report_path,
        r#"{"runtime":{"node":"24"},"outcome":"completed"}"#,
    )
    .unwrap();
    let expected = p.extract("node", Limits::default()).unwrap();
    let mut observed = p.extract("node", Limits::profile()).unwrap();
    assert_eq!(
        observed.metadata["profile_export"],
        json!({
            "sha256":format!("{:x}", Sha256::digest(raw.as_bytes())),
            "bytes":raw.len()
        })
    );
    assert_eq!(observed.records.last().unwrap().schema, "prepared.report");
    let mut records = vec![];
    observed
        .spill
        .as_mut()
        .unwrap()
        .visit(|r| {
            records.push(r);
            Ok(())
        })
        .unwrap();
    records.extend(observed.records);
    assert_eq!(records, expected.records);
}
