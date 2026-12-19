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
    let mut unsupported = header.clone();
    unsupported.schema_version += 1;
    assert!(python::profile_metadata(&unsupported).is_err());
    unsupported.schema_version = header.schema_version;
    unsupported.payload["thread_coverage"] = json!("main");
    assert!(python::profile_metadata(&unsupported).is_err());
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
