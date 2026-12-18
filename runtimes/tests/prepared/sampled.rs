use super::run;
use hunin_runtimes::Limits;

#[test]
#[ignore = "requires HUNIN_JAVA absolute selected full-JDK runtime"]
fn real_jfr_samples_keep_java_method_source_and_stack_evidence() {
    let (bytes, _) = run("HUNIN_JAVA", "Preview.java");
    let extraction = hunin_runtimes::jfr::extract(&bytes, "jvm", Limits::default()).unwrap();
    assert!(extraction.records.iter().any(|r| {
        r.schema == "jfr.frame"
            && r.function.as_deref() == Some("Preview.resize")
            && r.location
                .as_ref()
                .is_some_and(|s| s.contains("Preview.java:"))
    }));
}

#[test]
#[ignore = "requires HUNIN_GO absolute selected toolchain"]
fn real_go_profile_keeps_aggregate_cpu_units_inline_stacks_and_source() {
    let (bytes, report) = run("HUNIN_GO", "preview.go");
    assert!(report["runtime"].as_str().unwrap().starts_with("go1."));
    let extraction = hunin_runtimes::pprof::extract(&bytes, "go", Limits::default()).unwrap();
    let header = extraction
        .records
        .iter()
        .find(|r| r.schema == "pprof.profile")
        .unwrap();
    assert_eq!(header.payload["sample_types"][1]["unit"], "nanoseconds");
    assert!(
        extraction
            .records
            .iter()
            .any(|r| r.schema == "pprof.sample" && r.payload["values"][1].as_i64().unwrap() > 0)
    );
    assert!(extraction.records.iter().any(|r| {
        r.schema == "pprof.location"
            && r.function.as_deref() == Some("main.resize")
            && r.location
                .as_ref()
                .is_some_and(|s| s.contains("preview.go:"))
    }));
}
