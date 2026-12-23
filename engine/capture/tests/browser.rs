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

#[test]
#[ignore = "requires Firefox and Chromium"]
fn browser_page_sdk() {
    page_checks([("firefox", "HUNIN_FIREFOX"), ("chromium", "HUNIN_CHROMIUM")]);
}

#[test]
#[ignore = "requires Firefox, Chromium and tsc"]
fn browser_typescript_sdk() {
    page_checks([
        ("firefox-typescript", "HUNIN_FIREFOX"),
        ("browser-typescript", "HUNIN_CHROMIUM"),
    ]);
}
fn page_checks(inputs: [(&str, &str); 2]) {
    for (language, key) in inputs {
        let dir = tempfile::tempdir().unwrap();
        let guide = hunin_capture::sdk(language).unwrap();
        for (name, text) in guide["files"].as_object().unwrap() {
            let mut text = text.as_str().unwrap().to_owned();
            if language.starts_with("safari") && matches!(name.as_str(), "probe.ts" | "probe.js") {
                text = format!(
                    "function measured(){{const end=performance.now()+350;while(performance.now()<end){{}}}}\nmeasured();\n{text}"
                );
            }
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        if let Some(build) = guide["build"].as_array() {
            let mut args = build.iter().map(|s| s.as_str().unwrap());
            assert!(
                std::process::Command::new(args.next().unwrap())
                    .args(args)
                    .current_dir(dir.path())
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let mut plan = guide["plan"].clone();
        plan["argv"][0] = json!(std::env::var(key).unwrap());
        plan["cwd"] = json!(dir.path());
        plan["duration_ms"] = json!(30000);
        if language.starts_with("safari")
            && let Ok(parser) = std::env::var("HUNIN_ACORN")
        {
            plan["browser_instrument"] = json!(parser);
        }
        let reviewed = preview(&plan).unwrap();
        let mut events = vec![];
        let mut timeline = vec![];
        let mut process = vec![];
        let mut scripts = Value::Null;
        let out = record(
            &plan,
            &reviewed,
            &mut |id, row| {
                if id == "sdk" {
                    events.push(row);
                } else if id == "safari.timeline" {
                    timeline.push(row);
                } else if id == "process" {
                    process.push(row);
                } else if let Some(binding) = row["artifact"].get("bindings") {
                    scripts = binding.clone();
                }
                Ok(())
            },
            &mut || Ok(None),
        )
        .unwrap();
        assert!(
            out["checks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|check| check["passed"] == true),
            "{language} {out}"
        );
        assert!(events.iter().any(|e| e["scope"] == "browser_document"
            && e["value"] == 1777
            && e["context"].is_string()));
        assert!(events.iter().any(|e| e["kind"] == "custom"
            && e["value"]["items"] == 1
            && e["fields"]["value.items"]["unit"] == "count"));
        if language.starts_with("safari") {
            assert!(
                timeline
                    .iter()
                    .any(|entry| entry["scope"] == "automation_document"
                        && entry["name"] == "resource"
                        && entry["duration_ms"].is_number()),
                "{timeline:?}"
            );
            assert_eq!(timeline.last().unwrap()["complete"], true);
            assert_eq!(
                timeline.last().unwrap()["entries"],
                timeline
                    .iter()
                    .filter(|e| e["scope"] == "automation_document" && e["name"] != "timeline_end")
                    .count()
            );
            if plan.get("browser_instrument").is_some() {
                let entry = timeline
                    .iter()
                    .find(|e| e["name"] == "function_entries")
                    .unwrap();
                assert_eq!(entry["context"], events[0]["context"]);
                assert_eq!(entry["clock"], events[0]["clock"]);
                let frame = &entry["stack"][0];
                assert_eq!(frame["name"], "measured");
                assert_eq!(frame["original"]["lineNumber"], 0, "{entry}");
                assert!(frame["original"]["file"].as_str().unwrap().ends_with(
                    if language.ends_with("typescript") {
                        "probe.ts"
                    } else {
                        "probe.js"
                    }
                ));
            }
            let pid = &out["execution"]["browser"]["pid"];
            assert!(pid.is_number() && pid != &out["execution"]["pid"], "{out}");
            assert!(
                process
                    .iter()
                    .any(|r| r["pid"] == *pid && r["name"] == "resident_memory"),
                "{out}"
            );
        } else {
            assert_eq!(
                scripts[0]["sha256"],
                reviewed["binding"]["browser_script"]["sha256"]
            );
            if language.ends_with("-typescript") {
                assert!(
                    scripts[0]["source"]
                        .as_str()
                        .unwrap()
                        .contains("sourceMappingURL=data:")
                );
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "opens a new isolated visible Safari session. Requires existing automation permission and Node 22"]
fn safari_page_sdk() {
    page_checks([
        ("safari", "HUNIN_SAFARI_NODE"),
        ("safari-typescript", "HUNIN_SAFARI_NODE"),
    ]);
}
