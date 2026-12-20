use hunin_app::{BeginCapture, CaptureMetric, CapturePlan, compare_runs};
use hunin_core::{
    compare::{CheckOutcome, ComparisonStatus},
    control::{Controller, RunIntent},
    project::Project,
    query::{Context, Origin, Query, QueryLimits},
};
use hunin_runtimes::browser::BrowserKind;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::PathBuf, time::Duration};

#[test]
fn chromium_retries_match_the_original_launch_without_a_browser() {
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "p").unwrap();
    let investigation = project
        .create_investigation("i", "browser", json!({}))
        .unwrap();
    let run = project.create_run(&investigation, "r", json!({})).unwrap();
    let request = Controller::new(project.clone())
        .request_key(&Project::new_id().unwrap())
        .unwrap();
    let path = dir.path().join("removed");
    let original = json!({
        "browser_kind":"Chromium", "browser":path, "node":path, "workload":path,
        "driver":null, "driver_script":null, "environment":{}, "conditions":{},
        "read_paths":[], "write_paths":[],
        "ownership":"owned observer process group or job; resource scope does not imply page cpu ownership"
    });
    Controller::new(project.clone())
        .submit_known(
            &request.id,
            RunIntent::Launch {
                run: run.clone(),
                arguments: original,
            },
        )
        .unwrap();
    let plan = |workload| CapturePlan {
        request: request.clone(),
        run: run.clone(),
        target: hunin_app::CaptureTarget::Browser(hunin_app::BrowserCapturePlan {
            kind: BrowserKind::Chromium,
            browser: path.clone(),
            node: path.clone(),
            workload,
            driver: None,
            driver_script: None,
            environment: BTreeMap::new(),
            conditions: json!({}),
            read_paths: vec![],
            write_paths: vec![],
            #[cfg(target_os = "macos")]
            safari_scripts: vec![],
            #[cfg(target_os = "macos")]
            babel_root: None,
            #[cfg(target_os = "macos")]
            babel_node: None,
        }),
    };
    assert!(matches!(
        hunin_app::begin(project.clone(), plan(path.clone())).unwrap(),
        BeginCapture::Existing(_)
    ));
    assert!(matches!(
        hunin_app::begin(project, plan(path.with_extension("other"))),
        Err(hunin_app::Error::Core(
            hunin_core::project::Error::Conflict(_)
        ))
    ));
}

fn check_firefox_export(
    project: &Project,
    run: &hunin_core::project::Reference,
    report: &hunin_app::CaptureReport,
    passes: u32,
) {
    let view = project.revision().unwrap();
    let mut counts = BTreeMap::<String, BTreeMap<String, usize>>::new();
    let mut raw_bytes = 0;
    let mut stored = 0;
    project
        .scan_profile::<hunin_core::project::Error>(run, None, None, view, |source, row| {
            if source == report.collection_source {
                stored += 1;
                if row.schema == "browser.collection" {
                    raw_bytes = row.payload["metadata"]["profileBytes"].as_u64().unwrap();
                }
            } else if report.code_sources.iter().any(|id| id == source) {
                stored += 1;
                let key = if row.schema == "gecko.table-row" {
                    format!("table.{}", row.payload["table"].as_str().unwrap())
                } else {
                    row.schema
                };
                *counts
                    .entry(source.into())
                    .or_default()
                    .entry(key)
                    .or_default() += 1;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(stored, report.code_records);
    assert_eq!(counts.len(), report.code_sources.len());
    assert!(raw_bytes > 0);
    eprintln!(
        "firefox-export passes={passes} raw_bytes={raw_bytes} rows={stored} elapsed_ns={:?}",
        report.elapsed_ns
    );
    for (source, rows) in counts {
        let definition = project.source(run, &source).unwrap().definition().unwrap();
        eprintln!(
            "firefox-process pid={} rows={rows:?}",
            definition.metadata["process_id"]
        );
    }
}

fn asset_investigation(kind: BrowserKind, variable: &str) {
    let browser = PathBuf::from(std::env::var_os(variable).expect("set selected browser"));
    let node = PathBuf::from(std::env::var_os("HUNIN_NODE").expect("set selected Node observer"));
    let driver = match kind {
        BrowserKind::Firefox => Some(PathBuf::from(
            std::env::var_os("HUNIN_GECKODRIVER").expect("set selected geckodriver"),
        )),
        #[cfg(target_os = "macos")]
        BrowserKind::Safari => Some(PathBuf::from(
            std::env::var_os("HUNIN_SAFARIDRIVER").expect("set selected safaridriver"),
        )),
        BrowserKind::Chromium => None,
    };
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("runtimes/tests/fixtures/browser/assets");
    let data = tempfile::tempdir().unwrap();
    let project = Project::create(data.path(), "p").unwrap();
    let investigation = project
        .create_investigation(
            "i",
            "browser asset previews",
            json!({"resource_scope":"explicit process set; no page cpu attribution"}),
        )
        .unwrap();
    let input = project.directory().join("input");
    fs::create_dir(&input).unwrap();
    let mut expected = Vec::new();
    for asset in 0..2 {
        let name = format!("asset-{asset}.ppm");
        let pixels: Vec<u8> = (0..64 * 64 * 3)
            .map(|index| ((index * 19 + asset * 71 + index / 17) & 255) as u8)
            .collect();
        let mut original = b"P6\n64 64\n255\n".to_vec();
        original.extend(&pixels);
        fs::write(input.join(&name), original).unwrap();
        let mut output = b"P6\n32 32\n255\n".to_vec();
        for y in 0..32 {
            for x in 0..32 {
                let position = ((y * 2) * 64 + x * 2) * 3;
                output.extend(&pixels[position..position + 3]);
            }
        }
        expected.push((name, format!("asset-{asset}.preview.ppm"), output));
    }
    let mut trials = Vec::new();
    let mut retained = Vec::new();
    for variant in 0..2 {
        for repetition in 0..2 {
            let (base, minimum_targets) = match kind {
                BrowserKind::Chromium | BrowserKind::Firefox => (10000, 2),
                #[cfg(target_os = "macos")]
                BrowserKind::Safari => (100, 1),
            };
            let passes = base * (variant + 1);
            let run = project
                .create_run(
                    &investigation,
                    &format!("variant-{variant}-{repetition}"),
                    json!({"passes":passes,"asset_count":2,"input":"known-64x64-rgb8"}),
                )
                .unwrap();
            let output = project
                .directory()
                .join(format!("output-{variant}-{repetition}"));
            fs::create_dir(&output).unwrap();
            let request = Controller::new(project.clone())
                .request_key(&Project::new_id().unwrap())
                .unwrap();
            let plan = || CapturePlan {
                request: request.clone(),
                run: run.clone(),
                target: hunin_app::CaptureTarget::Browser(hunin_app::BrowserCapturePlan {
                    kind,
                    browser: browser.clone(),
                    node: node.clone(),
                    driver: driver.clone(),
                    driver_script: Some(fixtures.join("driver.cjs")),
                    workload: fixtures.join("browser-assets.html"),
                    conditions: json!({"algorithm":"nearest-neighbor-rgb8","passes":passes}),
                    environment: BTreeMap::from([
                        ("PREVIEW_INPUT".into(), input.to_string_lossy().into_owned()),
                        (
                            "PREVIEW_OUTPUT".into(),
                            output.to_string_lossy().into_owned(),
                        ),
                        ("PREVIEW_REPETITIONS".into(), passes.to_string()),
                    ]),
                    read_paths: vec![input.clone()],
                    write_paths: vec![output.clone()],
                    #[cfg(target_os = "macos")]
                    safari_scripts: if kind == BrowserKind::Safari {
                        vec![fixtures.join("browser-assets.js")]
                    } else {
                        vec![]
                    },
                    #[cfg(target_os = "macos")]
                    babel_root: (kind == BrowserKind::Safari).then(|| {
                        PathBuf::from(
                            std::env::var_os("HUNIN_BABEL_ROOT")
                                .expect("set selected Babel installation"),
                        )
                    }),
                    #[cfg(target_os = "macos")]
                    babel_node: (kind == BrowserKind::Safari).then(|| {
                        PathBuf::from(
                            std::env::var_os("HUNIN_BABEL_NODE")
                                .expect("set selected compiler Node"),
                        )
                    }),
                }),
            };
            let BeginCapture::Started(mut capture) =
                hunin_app::begin(project.clone(), plan()).unwrap()
            else {
                panic!("fresh browser capture")
            };
            let primary = capture.resource_source().definition().unwrap();
            assert_eq!(primary.target.as_ref().unwrap(), capture.target());
            #[cfg(target_os = "macos")]
            let actual_pid = primary.metadata["instance"]["pid"].as_u64().unwrap() as u32;
            let actual_executable = primary.metadata["instance"]["executable"].as_str().unwrap();
            assert!(
                !actual_executable.ends_with("/node"),
                "primary resources must describe actual browser rather than observer helper"
            );
            assert!(capture.resource_sources().count() >= minimum_targets);
            project.add_context(&run,Context{id:"caller-operation".into(),subject:"preview-operation".into(),origin:Origin::Contributed,value:json!({"assets":["asset-0.ppm","asset-1.ppm"],"resource_attribution":"none; selected process resources include other activity"}),corrects:None}).unwrap();
            capture.release().unwrap();
            let report = capture
                .finish_for(Duration::from_secs(90), Some("resizePreview"))
                .unwrap();
            let summary = &report.request.result.as_ref().unwrap()["evidence_quality"];
            assert_eq!(summary["collector"], "browser");
            if matches!(kind, BrowserKind::Chromium | BrowserKind::Firefox) {
                let arguments = &report.request.arguments;
                assert!(arguments.get("safari_scripts").is_none());
                assert!(arguments.get("babel_root").is_none());
                assert!(arguments.get("babel_node").is_none());
                assert!(!arguments["ownership"].as_str().unwrap().contains("Safari"));
            }
            assert_eq!(summary["streams"], report.code_sources.len());
            assert!(summary["observed"].as_u64().unwrap() > 0, "{summary}");
            assert_eq!(summary["function"], "resizePreview");
            assert!(report.application_success, "{}", report.application);
            assert!(!report.code_sources.is_empty());
            if kind == BrowserKind::Firefox {
                check_firefox_export(&project, &run, &report, passes);
            }
            assert!(report.targets.len() >= minimum_targets);
            #[cfg(target_os = "macos")]
            if kind == BrowserKind::Safari {
                hunin_platforms::inspect_process(actual_pid)
                    .expect("borrowed Safari application must survive observer cleanup");
            }
            assert!(
                !report.code_sources.contains(&report.collection_source),
                "collection metadata must not masquerade as page function evidence"
            );
            let manifest: Value =
                serde_json::from_slice(&fs::read(output.join("manifest.json")).unwrap()).unwrap();
            assert_eq!(manifest, report.application["output"]);
            let assets = manifest["assets"].as_array().unwrap();
            assert_eq!(assets.len(), expected.len());
            for (index, (name, destination, bytes)) in expected.iter().enumerate() {
                let actual = fs::read(output.join(destination)).unwrap();
                assert_eq!(&actual, bytes);
                assert_eq!(
                    assets[index],
                    json!({"input":name,"output":destination,"source_width":64,"source_height":64,"bytes":bytes.len(),"sha256":format!("{:x}",Sha256::digest(bytes))})
                );
            }
            let mut found = None;
            for source in &report.code_sources {
                let mut query = Query::new(run.clone());
                query.source = Some(source.clone());
                query.function = Some("resizePreview".into());
                let page = project.query(&query, QueryLimits::default(), None).unwrap();
                for entry in page.records {
                    let record = project.record(&entry.reference, None).unwrap();
                    if record
                        .location
                        .as_ref()
                        .is_some_and(|location| location.contains("browser-assets.js"))
                    {
                        found = Some((entry.reference, record));
                        break;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            let evidence =
                found.expect("known page function/source must appear in exported stream evidence");
            let descriptor = project
                .source(&run, &evidence.0.source)
                .unwrap()
                .definition()
                .unwrap();
            assert_eq!(
                descriptor.metadata["parent_collection"]["source"],
                report.collection_source
            );
            assert!(!descriptor.clocks.is_empty());
            retained.push(evidence);
            assert!(matches!(
                hunin_app::begin(project.clone(), plan()).unwrap(),
                BeginCapture::Existing(_)
            ));
            project
                .record_output_check(
                    &run,
                    "output-check",
                    "all preview bytes and manifest",
                    CheckOutcome::Passed,
                )
                .unwrap();
            trials.push(run);
            eprintln!(
                "browser-acceptance {kind:?} variant={variant} repetition={repetition} targets={} code_sources={} collection_complete={} warnings={}",
                report.targets.len(),
                report.code_sources.len(),
                report.collection_complete,
                report.warnings.len()
            );
        }
    }
    let result = compare_runs(
        &project,
        &trials[..2],
        &trials[2..],
        CaptureMetric::CaptureElapsed,
    )
    .unwrap();
    assert!(result.summary.declared_output_checks_preserved);
    assert!(matches!(
        result.summary.status,
        ComparisonStatus::Conditional | ComparisonStatus::UndefinedRatio
    ));
    assert_eq!(
        fs::read_dir(project.directory().join("tmp"))
            .unwrap()
            .count(),
        0
    );
    drop(project);
    let reopened = Project::open(data.path(), "p").unwrap();
    for (reference, expected) in retained {
        assert_eq!(reopened.record(&reference, None).unwrap(), expected);
    }
}

#[test]
#[ignore = "requires selected HUNIN_CHROME and HUNIN_NODE"]
fn chromium_asset_investigation() {
    asset_investigation(BrowserKind::Chromium, "HUNIN_CHROME");
}
#[test]
#[ignore = "requires selected HUNIN_FIREFOX/HUNIN_GECKODRIVER/HUNIN_NODE"]
fn firefox_asset_investigation() {
    asset_investigation(BrowserKind::Firefox, "HUNIN_FIREFOX");
}
#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires selected Safari/safaridriver, helper Node and explicit Babel/compiler Node"]
fn safari_asset_investigation() {
    asset_investigation(BrowserKind::Safari, "HUNIN_SAFARI");
}
