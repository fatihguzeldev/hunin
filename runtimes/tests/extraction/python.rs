use hunin_runtimes::{Limits, python};
use serde_json::json;

#[test]
fn python_keeps_call_edges_and_recursion_separate_from_elapsed_cost() {
    let input = json!({"runtime":"cpython","version":"3.14.6","thread_coverage":"bootstrap thread only","functions":[
      {"id":0,"name":"parent","file":"fixture.py","line":2,"calls":3,"recursive_calls":1,"total_seconds":0.4,"self_seconds":0.1,"callees":[{"callee":1,"calls":3,"recursive_calls":0,"total_seconds":0.3,"self_seconds":0.2}]},
      {"id":1,"name":"resize","file":"fixture.py","line":9,"calls":3,"recursive_calls":0,"total_seconds":0.3,"self_seconds":0.2,"callees":[]}
    ]});
    let extraction =
        python::extract(&serde_json::to_vec(&input).unwrap(), "p", Limits::default()).unwrap();
    let header = extraction
        .records
        .iter()
        .find(|r| r.id == "profile")
        .unwrap();
    assert_eq!(header.schema_version, 2);
    assert_eq!(
        python::profile_metadata(header).unwrap()["thread_coverage"],
        "unknown"
    );
    let function = extraction
        .records
        .iter()
        .find(|r| r.id == "function:0")
        .unwrap();
    assert_eq!(function.payload["recursive_calls"], 1);
    assert!(function.time.is_none());
    let edge = extraction
        .records
        .iter()
        .find(|r| r.schema == "python.cprofile-edge")
        .unwrap();
    assert_eq!(edge.payload["callee"], 1);
    assert_eq!(edge.payload["calls"], 3);
}

#[test]
fn negative_python_times_preserve_the_counts_and_the_other_elapsed_components() {
    let input = json!({"runtime":"pypy","version":"3.12.15","functions":[
        {"id":0,"name":"wait","calls":2,"recursive_calls":0,"total_seconds":0.1,
         "self_seconds":-0.01,"callees":[{"callee":0,"calls":1,"recursive_calls":0,
                                         "total_seconds":-0.03,"self_seconds":0.01}]}
    ]});
    let extracted =
        python::extract(&serde_json::to_vec(&input).unwrap(), "p", Limits::default()).unwrap();
    assert!(!extracted.capture_complete);
    let function = &extracted
        .records
        .iter()
        .find(|r| r.id == "function:0")
        .unwrap()
        .payload;
    assert_eq!(function["calls"], 2);
    assert_eq!(function["total_seconds"], 0.1);
    assert_eq!(function["self_seconds"], json!(null));
    assert_eq!(function["reported_self_seconds"], -0.01);
    let edge = &extracted
        .records
        .iter()
        .find(|r| r.id == "edge:0:0")
        .unwrap()
        .payload;
    assert_eq!(edge["total_seconds"], json!(null));
    assert_eq!(edge["reported_total_seconds"], -0.03);
    assert_eq!(edge["self_seconds"], 0.01);
    assert_eq!(edge["calls"], 1);
}

#[test]
fn reopened_legacy_python_headers_expose_a_corrected_view_and_the_original_evidence() {
    use hunin_core::project::Project;
    use hunin_core::records::{Record, SourceDefinition};

    let area = tempfile::tempdir().unwrap();
    let project = Project::create(area.path(), "legacy").unwrap();
    let investigation = project
        .create_investigation("i", "threads", json!({}))
        .unwrap();
    let run = project.create_run(&investigation, "r", json!({})).unwrap();
    let mut schema = python::schemas().remove(0);
    schema.version = 1;
    schema.fields.remove("thread_coverage");
    let source = project
        .register_source(
            &run,
            SourceDefinition {
                id: "profiler".into(),
                target: None,
                clocks: vec![],
                schemas: vec![schema],
                interpretation: "runtime-extractor-v1".into(),
                metadata: json!({}),
            },
        )
        .unwrap();
    let header = Record {
        id: "profile".into(),
        schema: "python.cprofile".into(),
        schema_version: 1,
        subject: "python".into(),
        time: None,
        function: None,
        location: None,
        operation: None,
        payload: json!({"runtime":"cpython", "version":"3.14.6", "thread_coverage":"bootstrap thread only"}),
    };
    source.append(std::slice::from_ref(&header)).unwrap();
    let reference = source.record_ref("profile");
    drop(source);
    drop(project);
    let reopened = Project::open(area.path(), "legacy").unwrap();
    let raw = reopened.record(&reference, None).unwrap();
    let metadata = python::profile_metadata(&raw).unwrap();
    assert_eq!(metadata["thread_coverage"], "unknown");
    assert_eq!(metadata["version"], "3.14.6");
    assert_eq!(raw, header);

    let mut future = raw;
    future.schema_version = 3;
    assert!(python::profile_metadata(&future).is_err());
}

#[test]
fn preserved_orphan_callee_diagnostics_do_not_claim_dropped_capture_data() {
    let input = json!({"runtime":"pypy","version":"3.12.15","functions":[{"id":0,"name":"load","file":"fixture.py","line":1,"calls":1,"recursive_calls":0,"total_seconds":0.1,"self_seconds":0.1,"callees":[{"callee":null,"callee_code":["builtin","<built-in function openssl_sha256>"],"callee_resolution":"missing_aggregate","calls":0,"recursive_calls":0,"total_seconds":0.0,"self_seconds":0.0}]}]});
    let extraction = python::extract(
        &serde_json::to_vec(&input).unwrap(),
        "pypy",
        Limits::default(),
    )
    .unwrap();
    assert!(extraction.capture_complete);
    assert_eq!(
        extraction.metadata["callee_resolution"]["unresolved_edges"],
        1
    );
    assert_eq!(
        extraction.metadata["callee_resolution"]["reported_calls_on_unresolved_edges"],
        0
    );
    assert_eq!(extraction.warnings.len(), 1);
    assert!(
        extraction
            .records
            .iter()
            .any(|r| r.schema == "python.cprofile-edge"
                && r.payload["callee_code"][1] == "<built-in function openssl_sha256>")
    );
}
