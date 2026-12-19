use super::*;

#[test]
fn chromium_mapping_cannot_borrow_debugger_bytes_from_another_profiler_session() {
    use hunin_runtimes::source_maps::{Binding, BoundMap, digest};
    let a = b"function resize() { return 1; }";
    let b = b"function resize() { return 2; }";
    let map_bytes=serde_json::to_vec(&json!({"version":3,"file":"generated.js","sources":["original.ts"],"sourcesContent":["function resize():number { return 1; }"],"names":[],"mappings":"AAAA"})).unwrap();
    let map = BoundMap::parse(
        a,
        &map_bytes,
        &Binding {
            generated_sha256: digest(a),
            map_sha256: digest(&map_bytes),
        },
        Limits::default(),
    )
    .unwrap();
    let profile = json!({"startTime":0,"endTime":10,"nodes":[{"id":1,"callFrame":{"functionName":"resize","scriptId":"7","url":"file:///generated.js","lineNumber":0,"columnNumber":0}}],"samples":[1],"timeDeltas":[1]});
    let body = json!({"kind":"chromium","profiles":[{"targetId":"page","sessionId":"page-session","profile":profile},{"targetId":"worker","sessionId":"worker-session","profile":profile}],"scripts":[{"scriptId":"7","url":"file:///generated.js","sessionId":"page-session","source":std::str::from_utf8(a).unwrap(),"sha256":digest(a)},{"scriptId":"7","url":"file:///generated.js","sessionId":"worker-session","source":std::str::from_utf8(b).unwrap(),"sha256":digest(b)}]});
    let mut extracted = browser::extract(&body, "b", Limits::default(), None).unwrap();
    let area = tempfile::tempdir().unwrap();
    let subject = extracted.streams[0]
        .extraction
        .records
        .iter()
        .find(|r| r.schema == "v8.node")
        .unwrap()
        .subject
        .clone();
    extracted.streams[0]
        .extraction
        .enable_spill(area.path())
        .unwrap();
    extracted.streams[0].extraction.flush_spill().unwrap();
    let projected = browser::maps::project_chromium(
        &map,
        &mut extracted,
        0,
        "file:///generated.js",
        Limits::default(),
    )
    .unwrap();
    assert_eq!(projected.records.len(), 1);
    assert_eq!(projected.records[0].subject, subject);
    assert!(
        browser::maps::project_chromium(
            &map,
            &mut extracted,
            1,
            "file:///generated.js",
            Limits::default()
        )
        .is_err()
    );
}

#[test]
fn gecko_source_mapping_cannot_upgrade_an_unsupported_raw_window_identity() {
    use hunin_runtimes::source_maps::{Binding, BoundMap, digest};
    let generated = b"function resize(){return 1}";
    let bytes = serde_json::to_vec(
        &json!({"version":3,"sources":["original.ts"],"names":[],"mappings":"AAAA"}),
    )
    .unwrap();
    let map = BoundMap::parse(
        generated,
        &bytes,
        &Binding {
            generated_sha256: digest(generated),
            map_sha256: digest(&bytes),
        },
        Limits::default(),
    )
    .unwrap();
    for window in [
        json!(11),
        json!(0),
        json!(u64::MAX),
        json!(9_007_199_254_740_992u64),
        json!(-1),
        json!(11.0),
    ] {
        let mut body = json!({"kind":"firefox","scopeBindings":{"realms":{"realms":[]}},"scripts":[{"scriptId":"file:///generated.js","url":"file:///generated.js","context":"page","page_url":"file:///main.html","source":std::str::from_utf8(generated).unwrap(),"sha256":digest(generated)}],"profile":{"meta":{"version":36,"sampleUnits":{"time":"ms"}},"pages":[{"innerWindowID":window,"url":"file:///main.html"}],"threads":[{"pid":7,"tid":7,"name":"GeckoMain","stringTable":["resize (file:///generated.js:1:1)"],"frameTable":{"schema":{"location":0,"innerWindowID":1},"data":[[0,window]]},"stackTable":{"schema":{"prefix":0,"frame":1},"data":[[null,0]]},"samples":{"schema":{"stack":0,"time":1},"data":[[0,1]]}}],"processes":[]}});
        let area = tempfile::tempdir().unwrap();
        let prepared = super::profiles::gecko_files(area.path());
        let doc = body.as_object_mut().unwrap().remove("profile").unwrap();
        std::fs::write(area.path().join("gecko.json"), doc.to_string()).unwrap();
        super::seal(&mut body, area.path(), "gecko.json");
        std::fs::write(&prepared.profile_path, body.to_string()).unwrap();
        let mut extracted = prepared.extract("collection", Limits::profile()).unwrap();
        let mapped = browser::maps::project_gecko(
            &map,
            &mut extracted,
            "file:///generated.js",
            "selected-page",
            Limits::default(),
        );
        assert_eq!(mapped.is_ok(), window == json!(11), "{window}");
        if let Ok(result) = mapped {
            assert!(result.records.is_empty());
            assert_eq!(result.spill.unwrap().len(), 1);
        }
    }
}

#[test]
#[ignore = "requires actual JS/TS browser recording, generated script and build-bound map"]
fn browser_typescript_projection_requires_debugger_bytes_and_survives_source_removal() {
    use hunin_runtimes::source_maps::{Binding, BoundMap, digest};
    let area = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for (name, variable) in [
        ("raw.json", "HUNIN_BROWSER_MAPPING_RECORDING"),
        ("generated.js", "HUNIN_BROWSER_GENERATED"),
        ("generated.js.map", "HUNIN_BROWSER_MAP"),
    ] {
        let copy = area.path().join(name);
        std::fs::copy(std::env::var_os(variable).unwrap(), &copy).unwrap();
        paths.push(copy);
    }
    let raw: Value = serde_json::from_slice(&std::fs::read(&paths[0]).unwrap()).unwrap();
    let js = std::fs::read(&paths[1]).unwrap();
    let map_bytes = std::fs::read(&paths[2]).unwrap();
    let map = BoundMap::parse(
        &js,
        &map_bytes,
        &Binding {
            generated_sha256: digest(&js),
            map_sha256: digest(&map_bytes),
        },
        Limits::default(),
    )
    .unwrap();
    let mut browser = browser::extract(&raw, "browser", Limits::default(), None).unwrap();
    let script = raw["scripts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["sha256"] == digest(&js) || s["binding"]["original_sha256"] == digest(&js))
        .unwrap();
    let mut projections = Vec::new();
    if raw["kind"] == "chromium" {
        for stream in 0..browser.streams.len() {
            if browser.streams[stream].extraction.metadata["session_id"] != script["sessionId"] {
                continue;
            }
            projections.push(
                browser::maps::project_chromium(
                    &map,
                    &mut browser,
                    stream,
                    script["url"].as_str().unwrap(),
                    Limits::default(),
                )
                .unwrap(),
            );
        }
        assert!(
            map.project_v8(
                script["scriptId"].as_str().unwrap(),
                "stale-build",
                &browser.streams[0].extraction.records,
                "prepared-page"
            )
            .is_err()
        );
    } else if raw["kind"] == "safari" {
        assert!(
            browser.streams[0].extraction.records.iter().any(
                |r| r.schema == "safari.call" && r.function.as_deref() == Some("resizePreview")
            ),
            "declared functions alone do not prove execution"
        );
        projections.push(
            browser::maps::project_safari(
                &map,
                &mut browser.streams[0],
                "prepared-page",
                Limits::default(),
            )
            .unwrap(),
        );
    } else {
        projections.push(
            browser::maps::project_gecko(
                &map,
                &mut browser,
                script["url"].as_str().unwrap(),
                "prepared-page",
                Limits::default(),
            )
            .unwrap(),
        );
        let mut shared_creator = raw.clone();
        fn add_same_url_worker(profile: &mut Value) -> Option<usize> {
            if let Some(threads) = profile["threads"].as_array_mut()
                && let Some(mut worker) = threads
                    .iter()
                    .find(|t| {
                        t["name"] == "GeckoMain"
                            && t["stringTable"].as_array().is_some_and(|s| {
                                s.iter().any(|v| {
                                    v.as_str().is_some_and(|s| s.contains("resizePreview"))
                                })
                            })
                    })
                    .cloned()
            {
                worker["name"] = json!("DOM Worker");
                worker["tid"] = json!(999_999_999);
                let index = threads.len();
                threads.push(worker);
                return Some(index);
            }
            profile["processes"]
                .as_array_mut()
                .and_then(|v| v.iter_mut().find_map(add_same_url_worker))
        }
        let worker_index = add_same_url_worker(&mut shared_creator["profile"]).unwrap();
        let mut shared_creator =
            browser::extract(&shared_creator, "browser", Limits::default(), None).unwrap();
        let projected = browser::maps::project_gecko(
            &map,
            &mut shared_creator,
            script["url"].as_str().unwrap(),
            "prepared-page",
            Limits::default(),
        )
        .unwrap();
        assert_eq!(
            projected.records.len(),
            projections.last().unwrap().records.len(),
            "creator window and source URL do not prove the worker executed selected-page bytes"
        );
        assert!(projected.records.iter().all(|r| {
            !r.payload["generated_record"]
                .as_str()
                .unwrap()
                .starts_with(&format!("thread-{worker_index}:"))
        }));
        let mut ambiguous = raw.clone();
        fn duplicate_page(profile: &mut Value) -> bool {
            if let Some(pages) = profile["pages"].as_array_mut()
                && let Some(page) = pages
                    .iter()
                    .find(|p| {
                        p["url"]
                            .as_str()
                            .is_some_and(|u| u.ends_with("browser-assets.html"))
                    })
                    .cloned()
            {
                pages.push(page);
                return true;
            }
            profile["processes"]
                .as_array_mut()
                .is_some_and(|v| v.iter_mut().any(duplicate_page))
        }
        assert!(duplicate_page(&mut ambiguous["profile"]));
        let mut ambiguous =
            browser::extract(&ambiguous, "browser", Limits::default(), None).unwrap();
        assert!(
            browser::maps::project_gecko(
                &map,
                &mut ambiguous,
                script["url"].as_str().unwrap(),
                "prepared-page",
                Limits::default()
            )
            .is_err()
        );
    }
    assert!(
        projections
            .iter()
            .any(|e| e
                .records
                .iter()
                .any(|r| r.function.as_deref() == Some("resizePreview")
                    && r.payload["line"] == 1
                    && r.location
                        .as_ref()
                        .is_some_and(|p| p.contains("browser-assets.ts:2:")))),
        "manually selected fixture declaration is TS line2"
    );
    let data = tempfile::tempdir().unwrap();
    let p = Project::create(data.path(), "p").unwrap();
    let i = p
        .create_investigation("i", "browser typescript", json!({}))
        .unwrap();
    let run = p.create_run(&i, "r", json!({})).unwrap();
    projections.push(map.records("build-map").unwrap());
    for (index, extracted) in projections.into_iter().enumerate() {
        let source = p
            .register_source(
                &run,
                SourceDefinition {
                    id: format!("map-{index}"),
                    target: None,
                    schemas: extracted.schemas,
                    clocks: extracted.clocks,
                    interpretation: "browser-map-v1".into(),
                    metadata: extracted.metadata,
                },
            )
            .unwrap();
        for (n, batch) in extracted.records.chunks(128).enumerate() {
            source.append_batch(&n.to_string(), batch).unwrap();
        }
        source.close(json!({"complete":true})).unwrap();
    }
    for file in paths {
        std::fs::remove_file(file).unwrap();
    }
    drop(p);
    let p = Project::open(data.path(), "p").unwrap();
    let mut q = Query::new(run);
    q.function = Some("resizePreview".into());
    assert!(
        !p.query(&q, QueryLimits::default(), None)
            .unwrap()
            .records
            .is_empty()
    );
}
