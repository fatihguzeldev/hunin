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
    for extra in [
        json!({"frame":"C".repeat(32)}),
        json!({"frame_loader":"D".repeat(32)}),
        json!({"frame":selection["target"],"frame_loader":"D".repeat(32)}),
        json!({"frame":"C".repeat(32),"frame_loader":"invalid"}),
        json!({"worker":selection["target"]}),
        json!({"worker":"../other"}),
        json!({"follow_workers":1}),
        json!({"worker":"C".repeat(32),"follow_workers":true}),
        json!({"frame":"C".repeat(32),"frame_loader":"D".repeat(32),"worker":"E".repeat(32)}),
    ] {
        plan["browser_context"]
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert!(preview(&plan).is_err(), "{extra}");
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
    use hunin_capture::{BrowserInspection, preview, record};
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
    struct Client(WebSocket<TcpStream>, u32, Vec<Value>);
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
                vec![],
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
                if data["method"] == "Target.attachedToTarget" {
                    let info = &data["params"]["targetInfo"];
                    assert_eq!(info["type"], "worker");
                    self.2.push(info["targetId"].clone());
                }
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
        fn current_worker(&mut self) -> Value {
            self.call(
                "Target.setAutoAttach",
                json!({"autoAttach":true,"waitForDebuggerOnStart":false,
                "filter":[{"type":"worker"},{"exclude":true}],"flatten":true}),
            );
            self.call("Page.getFrameTree", json!({}));
            assert_eq!(self.2.len(), 1);
            self.2[0].clone()
        }
        fn evaluate(&mut self, expression: &str) {
            let result = self.call("Runtime.evaluate", json!({"expression":expression}));
            assert!(result.get("exceptionDetails").is_none(), "{result}");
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
                    if row["kind"] == "browser.attached" && rows.is_empty() {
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
    fn verify_world(artifact: &Value, selection: &Value) -> Value {
        let meta = &artifact["bindings"];
        assert!(meta["version"]["jsVersion"].is_string());
        assert_eq!(meta["page"], selection["target"]);
        assert_eq!(meta["page_loader"], selection["loader"]);
        let bytes = STANDARD
            .decode(artifact["base64"].as_str().unwrap())
            .unwrap();
        let rows = hunin_cpuprofile::decode_bound(&bytes, Some(meta)).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("sharedAcrossWorlds"));
        let (function, file) = if meta.get("parent_frame").is_some() {
            ("nestWorldBusy", "nest.ts")
        } else {
            ("mainWorldBusy", "main.ts")
        };
        assert!(rows.iter().all(|r| r["context"] == meta["context"]
            && r["worker"] == meta["worker"]
            && r["frame"] == meta["frame"]
            && r["page_loader"] == selection["loader"]));
        assert!(
            rows[0]["started_ns"].as_u64().unwrap()
                <= rows[0]["stop_requested_ns"].as_u64().unwrap()
        );
        assert!(
            rows[0]["stop_requested_ns"].as_u64().unwrap()
                <= rows[0]["stopped_ns"].as_u64().unwrap()
        );
        assert!(
            rows.iter()
                .filter_map(|r| r["stack"].as_array())
                .flatten()
                .any(|f| f["name"] == function
                    && f["original"]["file"] == file
                    && f["original"]["lineNumber"] == 2),
            "missing selected source location: {meta}"
        );
        meta.clone()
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
            "<script>globalThis.ticks=1;globalThis.unrelated=new Worker(URL.createObjectURL(new Blob(['setInterval(function excludedWorker(){},2)']))); setInterval(function unrelatedTab(){globalThis.ticks++},15)</script>",
        );
        file(
            "shared.js",
            "setInterval(function sharedAcrossWorlds(){const until=performance.now()+2;while(performance.now()<until){}},15);",
        );
        file("child.html", "<iframe src='grandchild.html'></iframe>");
        file(
            "grandchild.html",
            "<script src='nest.js'></script><script src='shared.js'></script><script>setInterval(function nestedFrame(){const until=performance.now()+3;while(performance.now()<until){}},10)</script>",
        );
        // tsc --target es2022 --sourceMap --inlineSources main.ts
        let script = file("main.js", include_str!("fixtures/browser/main.js"));
        let map = file("main.js.map", include_str!("fixtures/browser/main.js.map"));
        // Equivalent source positions with a different name and resource.
        let nested_script = file(
            "nest.js",
            &include_str!("fixtures/browser/main.js")
                .replace("mainWorldBusy", "nestWorldBusy")
                .replace("main.js.map", "nest.js.map"),
        );
        let nested_map = file(
            "nest.js.map",
            &include_str!("fixtures/browser/main.js.map").replace("main", "nest"),
        );
        let selected = file(
            "main.html",
            &format!(
                r#"<iframe src="child.html"></iframe><script src="main.js"></script><script src="shared.js"></script><script>
const makeWorker = () => new Worker(URL.createObjectURL(new Blob([{}])));
setTimeout(()=>globalThis.primary=makeWorker(),350);
</script>"#,
                json!(include_str!("fixtures/browser/main.js"))
            ),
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
        let (mut unrelated, other_selection) = browser.page(port, &other);
        let (mut page, selection) = browser.page(port, &selected);
        let pid = shell.0.id();
        let mut plan = json!({"mode":"attach","pid":pid,"duration_ms":1250,"inputs":[script,map,nested_script,nested_map],"sources":["chromium.page","process"],"browser_context":selection});
        let (result, rows) = observe(&plan, || {});
        assert_eq!(result["sources"][0]["status"], "complete", "{result}");
        let artifact = &rows[1]["artifact"];
        let data = STANDARD
            .decode(artifact["base64"].as_str().unwrap())
            .unwrap();
        let profile = std::str::from_utf8(&data).unwrap();
        for excluded in [
            "sharedAcrossWorlds",
            "nestWorldBusy",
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
        let tree = page.call("Page.getFrameTree", json!({}));
        let child = &tree["frameTree"]["childFrames"][0];
        let nested = &child["childFrames"][0]["frame"];
        assert!(nested["loaderId"].is_string());
        let lifetime = preview(&plan).unwrap()["binding"]["target"]["lifetime"].clone();
        let mut request =
            json!({"pid":pid,"lifetime":lifetime,"port":port,"page":selection["target"]});
        let documents = BrowserInspection::prepare(&request).unwrap().run().unwrap();
        let contexts = documents["contexts"].as_array().unwrap();
        assert_eq!(contexts.len(), 3, "{documents}");
        assert!(contexts.iter().all(|entry| entry["kind"] != "worker"));
        assert_eq!(contexts[0]["selection"]["loader"], selection["loader"]);
        let draft = &contexts
            .iter()
            .find(|row| row["selection"]["frame"] == nested["id"])
            .unwrap()["selection"];
        assert_eq!(draft["frame_loader"], nested["loaderId"]);
        assert_eq!(documents["lifetime"], lifetime);
        request["workers"] = json!(true);
        request["loader"] = json!("0".repeat(32));
        assert!(BrowserInspection::prepare(&request).unwrap().run().is_err());
        request["loader"] = selection["loader"].clone();
        let report = BrowserInspection::prepare(&request).unwrap().run().unwrap();
        let worker_selection = &report["contexts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == "worker")
            .unwrap()["selection"];
        for forbidden in [
            "file:",
            "child.html",
            "blob:",
            other_selection["target"].as_str().unwrap(),
        ] {
            assert!(!report.to_string().contains(forbidden));
        }
        request["lifetime"] = json!("stale");
        assert!(BrowserInspection::prepare(&request).is_err());
        plan["lifetime"] = json!("stale");
        assert!(preview(&plan).is_err());
        plan["lifetime"] = documents["lifetime"].clone();
        plan["duration_ms"] = json!(950);
        plan["browser_context"] = draft.clone();
        let (result, rows) = observe(&plan, || {});
        assert_eq!(result["sources"][0]["status"], "complete", "{result}");
        let frame = verify_world(&rows[1]["artifact"], &selection);
        assert_eq!(frame["shared_resources"], 1);
        assert_eq!(frame["frame"], nested["id"]);
        assert_eq!(frame["parent_frame"], child["frame"]["id"]);
        assert_eq!(frame["loader"], nested["loaderId"]);
        assert!(frame.get("worker").is_none());
        let (moved, rows) = observe(&plan, || {
            page.call(
                "Page.navigate",
                json!({"frameId":nested["id"],"url":"about:blank"}),
            );
        });
        assert_eq!(moved["sources"][0]["status"], "partial", "{moved}");
        assert!(!rows.iter().any(|r| r.get("artifact").is_some()));
        let (stale, rows) = observe(&plan, || panic!("stale nested loader"));
        assert!(rows.is_empty() && stale["sources"][0]["status"] == "failed");
        let worker = page.current_worker();
        assert_eq!(worker_selection["worker"], worker);
        let foreign = unrelated.current_worker();
        plan["browser_context"] = selection.clone();
        plan["browser_context"]["worker"] = foreign.clone();
        let (wrong, rows) = observe(&plan, || panic!("worker from another page"));
        assert!(rows.is_empty() && wrong["sources"][0]["status"] == "failed");
        plan["browser_context"]["worker"] = worker.clone();
        let (result, rows) = observe(&plan, || {});
        assert_eq!(result["sources"][0]["status"], "complete", "{result}");
        assert_eq!(rows.len(), 2);
        let primary = verify_world(&rows[1]["artifact"], &selection);
        assert_eq!(primary["worker"], worker);
        assert!(primary.get("frame").is_none());
        assert_ne!(primary["context"], frame["context"]);
        plan["browser_context"] = selection.clone();
        plan["browser_context"]["follow_workers"] = json!(true);
        plan["duration_ms"] = json!(1500);
        let (followed, rows) = observe(&plan, || {
            page.evaluate("setTimeout(()=>globalThis.late=makeWorker(),120)")
        });
        assert_eq!(followed["sources"][0]["status"], "complete", "{followed}");
        let profiles = rows
            .iter()
            .filter_map(|row| row.get("artifact"))
            .map(|a| verify_world(a, &selection))
            .collect::<Vec<_>>();
        assert_eq!(profiles.len(), 3, "{profiles:?}");
        let contexts = profiles
            .iter()
            .map(|m| m["context"].as_str().unwrap())
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(contexts.len(), 3);
        assert!(
            profiles
                .iter()
                .any(|m| m["worker"] == worker && m["context"] == primary["context"])
        );
        assert!(profiles.iter().all(|m| m["worker"] != foreign));
        let later = profiles
            .iter()
            .find(|m| m["worker"].is_string() && m["worker"] != worker)
            .unwrap();
        assert!(
            later["discovered_ns"].as_u64().unwrap() > profiles[0]["started_ns"].as_u64().unwrap()
        );
        let (lost, rows) = observe(&plan, || {
            page.evaluate("setTimeout(()=>primary.terminate(),180)")
        });
        assert_eq!(lost["sources"][0]["status"], "partial", "{lost}");
        assert!(
            rows.iter()
                .any(|row| row["kind"] == "browser.context_gap" && row["worker"] == worker)
        );
        let retained = rows
            .iter()
            .filter_map(|r| r.get("artifact"))
            .collect::<Vec<_>>();
        assert_eq!(retained.len(), 2);
        for artifact in retained {
            assert_ne!(verify_world(artifact, &selection)["worker"], worker);
        }
        plan["browser_context"] = selection.clone();
        plan["browser_context"]["worker"] = worker.clone();
        let (stale, rows) = observe(&plan, || panic!("ended worker"));
        assert!(rows.is_empty() && stale["sources"][0]["status"] == "failed");
        plan["browser_context"] = selection.clone();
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
