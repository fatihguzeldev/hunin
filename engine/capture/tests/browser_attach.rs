use hunin_capture::preview;
use serde_json::json;

#[test]
fn document_selection_requires_bounded_explicit_attach() {
    let selection = json!({"target":"A".repeat(32),"loader":"B".repeat(32),"port":9222});
    let mut plan = json!({"pid":std::process::id(),"mode":"attach","duration_ms":1000,"sources":["chromium.page"],"browser_context":selection});
    for value in [json!(0), json!(65536), json!("9222")] {
        plan["browser_context"]["port"] = value;
        assert!(preview(&plan).is_err());
    }
    plan["browser_context"] = selection.clone();
    for field in ["loader", "target"] {
        plan["browser_context"][field] = json!("../other");
        assert!(preview(&plan).is_err());
        plan["browser_context"] = selection.clone();
    }
    plan["browser_context"]["url"] = json!("ws://invalid");
    assert!(preview(&plan).is_err());
    plan["browser_context"] = selection.clone();
    for value in [json!(0), json!(30001), json!(null)] {
        plan["duration_ms"] = value;
        assert!(preview(&plan).is_err());
    }
    plan["duration_ms"] = json!(500);
    assert_eq!(
        preview(&plan).unwrap()["admissible"],
        false,
        "test process is not Chromium"
    );
    plan["sources"] = json!(["process"]);
    assert!(preview(&plan).is_err());
    assert!(preview(&json!({"mode":"launch","argv":[std::env::current_exe().unwrap()],"browser_context":selection,"duration_ms":500,"sources":["chromium.page"]})).is_err());
    assert!(
        preview(&json!({"pid":std::process::id(),"duration_ms":500,"sources":["chromium.page"]}))
            .is_err()
    );
}

mod fixture {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use hunin_capture::{preview, record};
    use serde_json::{Value, json};
    use std::{
        fs,
        net::{TcpListener, TcpStream},
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };
    use tungstenite::{Message, WebSocket};

    struct Shell(Child);
    impl Drop for Shell {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    struct Client(WebSocket<TcpStream>, u32);
    impl Client {
        fn connect(port: u16, path: &str) -> Self {
            let addr = format!("127.0.0.1:{port}");
            let stream = TcpStream::connect(&addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            Self(
                tungstenite::client(format!("ws://{addr}{path}"), stream)
                    .unwrap()
                    .0,
                0,
            )
        }
        fn call(&mut self, method: &str, params: Value) -> Value {
            self.1 += 1;
            self.0
                .send(Message::text(
                    json!({"id":self.1,"method":method,"params":params}).to_string(),
                ))
                .unwrap();
            loop {
                let data: Value =
                    serde_json::from_str(self.0.read().unwrap().to_text().unwrap()).unwrap();
                if data["id"] == self.1 {
                    assert!(data.get("error").is_none(), "{data}");
                    return data["result"].clone();
                }
            }
        }
        fn page(&mut self, port: u16, path: &std::path::Path) -> (Self, Value) {
            let path = path.display().to_string().replace('\\', "/");
            let url = format!("file:///{}", path.trim_start_matches('/'));
            let target = self.call("Target.createTarget", json!({"url":url}))["targetId"].clone();
            let mut page = Self::connect(
                port,
                &format!("/devtools/page/{}", target.as_str().unwrap()),
            );
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                let frame = page.call("Page.getFrameTree", json!({}));
                let frame = &frame["frameTree"]["frame"];
                if frame["url"] == url && page.ticks() > 0 {
                    return (
                        page,
                        json!({"target":target,"loader":frame["loaderId"],"port":port}),
                    );
                }
                assert!(Instant::now() < until, "fixture failed to load");
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        fn ticks(&mut self) -> u64 {
            self.call("Runtime.evaluate",json!({"expression":"globalThis.ticks"}))["result"]["value"].as_u64().unwrap_or_default()
        }
    }
    fn observe(plan: &Value, mut on_ready: impl FnMut()) -> (Value, Vec<Value>) {
        let review = preview(plan).unwrap();
        assert_eq!(review["admissible"], true, "{review}");
        assert_eq!(review["effects"]["launches"], 0);
        assert_eq!(
            review["effects"]["browser_context"]["selection"],
            plan["browser_context"]
        );
        let mut rows = vec![];
        let outcome = record(
            plan,
            &review,
            &mut |source, row| {
                if source == "chromium.page" {
                    if row["kind"] == "browser.attached" {
                        on_ready()
                    }
                    rows.push(row);
                }
                Ok(())
            },
            &mut || Ok(None),
        )
        .unwrap();
        (outcome, rows)
    }
    pub(super) fn run() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, body: &str| {
            let path = dir.path().join(name);
            fs::write(&path, body).unwrap();
            path
        };
        let other = file(
            "other.html",
            "<script>globalThis.ticks=1; setInterval(function unrelatedTab(){globalThis.ticks++},15)</script>",
        );
        file(
            "child.html",
            "<script>setInterval(function nestedFrame(){const until=performance.now()+3;while(performance.now()<until){}},10)</script>",
        );
        // tsc --target es2022 --sourceMap --inlineSources main.ts
        let script = file("main.js", include_str!("fixtures/browser/main.js"));
        let map = file("main.js.map", include_str!("fixtures/browser/main.js.map"));
        let selected = file(
            "main.html",
            r#"<iframe src="child.html"></iframe><script src="main.js"></script><script>
setTimeout(()=>new Worker(URL.createObjectURL(new Blob(["setInterval(function excludedWorker(){},2)"]))),350);
</script>"#,
        );
        let profile = dir.path().join("isolated");
        let mut shell = Shell(
            Command::new(std::env::var("HUNIN_CHROMIUM").unwrap())
                .args([
                    "--headless",
                    "--no-first-run",
                    "--disable-background-networking",
                    "--disable-extensions",
                    "--remote-debugging-port=0",
                ])
                .arg(format!("--user-data-dir={}", profile.display()))
                .arg("about:blank")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let (port, mut browser) = loop {
            if let Ok(data) = fs::read_to_string(profile.join("DevToolsActivePort")) {
                let mut lines = data.lines();
                if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                    let port = port.parse().unwrap();
                    break (port, Client::connect(port, path));
                }
            }
            assert!(
                shell.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "headless fixture did not start"
            );
            std::thread::sleep(Duration::from_millis(30));
        };
        let (mut unrelated, _) = browser.page(port, &other);
        let (mut page, selection) = browser.page(port, &selected);
        let pid = shell.0.id();
        let mut plan = json!({"mode":"attach","pid":pid,"duration_ms":1250,"inputs":[script,map],"sources":["chromium.page","process"],"browser_context":selection});
        let (result, rows) = observe(&plan, || {});
        assert_eq!(result["sources"][0]["status"], "complete", "{result}");
        let artifact = &rows[1]["artifact"];
        let data = STANDARD
            .decode(artifact["base64"].as_str().unwrap())
            .unwrap();
        let profile = std::str::from_utf8(&data).unwrap();
        for excluded in [
            "nestedFrame",
            "child.html",
            "excludedWorker",
            "unrelatedTab",
            "other.html",
        ] {
            assert!(!profile.contains(excluded), "{excluded} outside selection")
        }
        let decoded = hunin_cpuprofile::decode_bound(&data, artifact.get("bindings")).unwrap();
        assert!(
            decoded
                .iter()
                .all(|r| r["context"] == rows[0]["context"] && r["loader"] == selection["loader"])
        );
        assert!(
            decoded
                .iter()
                .filter_map(|r| r["stack"].as_array())
                .flatten()
                .any(|f| f["name"] == "mainWorldBusy"
                    && f["lineNumber"] == 2
                    && f["script_hash"].is_string()
                    && f["original"]["file"] == "main.ts"
                    && f["original"]["lineNumber"] == 2),
            "script status: {:?}",
            decoded
                .iter()
                .filter(|r| r["kind"] == "cpuprofile.script")
                .collect::<Vec<_>>()
        );
        assert!(page.ticks() > 1);
        let before = unrelated.ticks();
        plan["duration_ms"] = json!(500);
        for reason in [
            "missing declared map",
            "declared script or map changed",
            "no declared script matches the engine hash",
        ] {
            // The map still exists on disk in the first run but was never declared.
            // The second changes a declared file after the browser has attached.
            // On the third, Chromium is still running the old bytes at the same URL.
            plan["inputs"] = if reason == "missing declared map" {
                json!([script])
            } else {
                json!([script, map])
            };
            let (generated, rows) = observe(&plan, || {
                if reason == "declared script or map changed" {
                    fs::write(&script, "function replacedAfterLoad(){}").unwrap();
                }
            });
            assert_eq!(generated["sources"][0]["status"], "complete", "{generated}");
            let artifact = &rows[1]["artifact"];
            let bytes = STANDARD
                .decode(artifact["base64"].as_str().unwrap())
                .unwrap();
            let decoded = hunin_cpuprofile::decode_bound(&bytes, artifact.get("bindings")).unwrap();
            assert!(
                decoded.iter().any(|r| r["kind"] == "cpuprofile.script"
                    && r["reason"] == reason
                    && r["url"].as_str().is_some_and(|s| s.ends_with("/main.js"))),
                "{reason}"
            );
            assert!(
                decoded
                    .iter()
                    .filter_map(|r| r["stack"].as_array())
                    .flatten()
                    .any(|f| f["name"] == "mainWorldBusy"
                        && f["lineNumber"] == 2
                        && f.get("original").is_none())
            );
        }
        fs::write(&script, include_str!("fixtures/browser/main.js")).unwrap();
        let guard = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        guard.set_nonblocking(true).unwrap();
        plan["browser_context"]["port"] = json!(guard.local_addr().unwrap().port());
        let (blocked, rows) = observe(&plan, || panic!("wrong socket"));
        assert!(rows.is_empty() && blocked["sources"][0]["status"] == "failed");
        assert!(matches!(guard.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        plan["browser_context"] = selection.clone();
        let (moved, rows) = observe(&plan, || {
            page.call("Page.navigate", json!({"url":"about:blank"}));
        });
        assert_eq!(moved["sources"][0]["status"], "partial", "{moved}");
        assert_eq!(rows.len(), 1);
        let (stale, rows) = observe(&plan, || panic!("stale loader"));
        assert!(rows.is_empty() && stale["sources"][0]["status"] == "failed");
        let (second, next) = browser.page(port, &selected);
        plan["browser_context"] = next.clone();
        let (closed, rows) = observe(&plan, || {
            browser.call("Target.closeTarget", json!({"targetId":next["target"]}));
        });
        drop(second);
        assert_eq!(closed["sources"][0]["status"], "partial", "{closed}");
        assert_eq!(rows.len(), 1);
        assert!(shell.0.try_wait().unwrap().is_none());
        assert!(unrelated.ticks() > before);
        let _ = browser
            .0
            .send(Message::text(r#"{"id":1000,"method":"Browser.close"}"#));
        for _ in 0..50 {
            if shell.0.try_wait().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
#[ignore = "requires HUNIN_CHROMIUM headless shell with an independent disposable profile"]
fn chromium_selected_document() {
    fixture::run()
}
