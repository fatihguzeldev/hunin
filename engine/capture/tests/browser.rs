use base64::{Engine, engine::general_purpose::STANDARD};
use hunin_capture::{preview, record};
use serde_json::{Value, json};

#[test]
#[ignore = "requires a Chromium headless shell in HUNIN_CHROMIUM"]
fn chromium_startup_trace() {
    let binary = std::env::var("HUNIN_CHROMIUM").unwrap();
    let plan = json!({"mode":"prepared","argv":[binary,"--headless","--disable-background-networking","--dump-dom","data:text/html,<script>document.write(1700%2B77)</script>"],"sources":["process","chromium.trace"],"duration_ms":30000,"preparation_ms":30000});
    let mut trace = None;
    let outcome = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |source, row| {
            if source == "chromium.trace" {
                let bytes = STANDARD
                    .decode(row["artifact"]["base64"].as_str().unwrap())
                    .unwrap();
                trace = Some(serde_json::from_slice::<Value>(&bytes).unwrap());
            }
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    assert!(
        outcome["execution"]["stdout"]
            .as_str()
            .is_some_and(|s| s.contains("1777")),
        "{outcome}"
    );
    assert!(trace.is_some(), "{outcome}");
    assert!(
        trace.unwrap()["traceEvents"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );
}

#[test]
#[ignore = "requires a Firefox binary in HUNIN_FIREFOX"]
fn firefox_shutdown_profile() {
    let binary = std::env::var("HUNIN_FIREFOX").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let screenshot = dir.path().join("output.png");
    fs_fixture(dir.path()).unwrap();
    let url = format!("file://{}", dir.path().join("probe.html").display());
    let plan = json!({"mode":"prepared","argv":[binary,"--headless","--screenshot",screenshot,url],"sources":["process","firefox.profile"],"duration_ms":30000,"preparation_ms":30000});
    let mut report = None;
    let outcome = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |source, row| {
            if source == "firefox.profile" {
                let bytes = STANDARD
                    .decode(row["artifact"]["base64"].as_str().unwrap())
                    .unwrap();
                report = Some(serde_json::from_slice::<Value>(&bytes).unwrap());
            }
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    hunin_capture::drain_cleanup();
    assert!(screenshot.is_file(), "{outcome}");
    assert!(report.is_some(), "{outcome}");
    let report = report.unwrap();
    assert!(
        report["threads"]
            .as_array()
            .is_some_and(|threads| !threads.is_empty())
    );
    assert_eq!(report["meta"]["version"], 36);
}
fn fs_fixture(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::write(
        path.join("probe.html"),
        "<!doctype html><body><script>function sum(){let n=0;for(let i=0;i<1e6;i++){n+=Math.sin(i)}return n}document.body.textContent=sum()</script>",
    )
}
