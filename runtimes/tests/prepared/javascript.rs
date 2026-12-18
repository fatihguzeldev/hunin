use super::run;
use hunin_runtimes::{Limits, v8};

#[test]
#[ignore = "requires HUNIN_NODE absolute selected runtime"]
fn real_node_profile_observes_prepared_pixel_work_after_the_gate() {
    let (bytes, _) = run("HUNIN_NODE", "preview.cjs");
    let extracted = v8::extract(&bytes, "node-process", Limits::default()).unwrap();
    assert!(extracted.records.iter().any(|r| {
        r.schema == "v8.sample"
            && r.function.as_deref() == Some("resize")
            && r.location
                .as_ref()
                .is_some_and(|p| p.contains("preview.cjs"))
    }));
}

#[test]
#[ignore = "requires HUNIN_DENO absolute selected runtime"]
fn real_deno_inspector_profile_retains_its_own_v8_source_identity() {
    let (bytes, report) = run("HUNIN_DENO", "preview.cjs");
    assert!(report["runtime"]["deno"].is_string());
    let extracted = v8::extract(&bytes, "deno-process", Limits::default()).unwrap();
    assert!(
        extracted
            .records
            .iter()
            .any(|r| r.schema == "v8.sample" && r.function.as_deref() == Some("resize"))
    );
}

#[test]
#[ignore = "requires HUNIN_BUN absolute selected runtime"]
fn real_bun_inspector_profile_is_stoppable_before_owned_exit() {
    let (bytes, report) = run("HUNIN_BUN", "preview.cjs");
    assert!(report["runtime"]["bun"].is_string());
    let extracted = v8::extract(&bytes, "bun-process", Limits::default()).unwrap();
    assert!(
        extracted
            .records
            .iter()
            .any(|r| r.schema == "v8.sample" && r.function.as_deref() == Some("resize"))
    );
}
