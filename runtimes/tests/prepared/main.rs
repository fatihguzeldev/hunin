mod build_reuse;
mod javascript;
mod managed_reuse;
mod paths;
mod php_monitor;
mod python;
mod ruby;
mod sampled;

use hunin_core::{
    execution::PreparedProcess,
    project::Project,
    query::{Query, QueryLimits},
};
use hunin_runtimes::{Extraction, Limits, PreparedRuntime, RuntimeKind, prepare};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};

fn run(runtime_var: &str, fixture: &str) -> (Vec<u8>, Value) {
    let executable = PathBuf::from(
        std::env::var(runtime_var).expect("set the selected absolute runtime executable"),
    );
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let temp = tempfile::tempdir().unwrap();
    let kind = match runtime_var {
        "HUNIN_NODE" => RuntimeKind::Node,
        "HUNIN_DENO" => RuntimeKind::Deno,
        "HUNIN_BUN" => RuntimeKind::Bun,
        "HUNIN_PYTHON" => RuntimeKind::CPython,
        "HUNIN_PYPY" => RuntimeKind::PyPy,
        "HUNIN_RUBY" => RuntimeKind::CRuby,
        "HUNIN_JAVA" => RuntimeKind::HotSpot,
        "HUNIN_GO" => RuntimeKind::Go,
        _ => panic!("unsupported test runtime"),
    };
    let mut prepared = prepare(
        kind,
        &executable,
        &root.join("tests/fixtures/preview").join(fixture),
        temp.path(),
    )
    .unwrap();
    prepared
        .launch
        .environment
        .insert("HUNIN_FINALIZE_GATE".into(), "1".into());
    assert!(!prepared.schemas().is_empty());
    let profile = prepared.profile_path.clone();
    let report = prepared.report_path.clone();
    let mut process = PreparedProcess::spawn(&prepared.launch).unwrap();
    let data = tempfile::tempdir().unwrap();
    let project = Project::create(data.path(), "runtime").unwrap();
    let investigation = project
        .create_investigation("i", "runtime source retention", json!({}))
        .unwrap();
    let run = project.create_run(&investigation, "r", json!({})).unwrap();
    let target = project
        .register_target(&run, "process", json!({"pid":process.id()}), true)
        .unwrap();
    let source = project
        .register_source(&run, prepared.definition("code", &target))
        .unwrap();
    process.await_start(Duration::from_secs(60)).unwrap();
    process.await_ready(Duration::from_secs(10)).unwrap();
    source
        .ready(json!({"gate":"profiler ready before application release"}))
        .unwrap();
    assert!(
        !profile.exists() || fs::metadata(&profile).unwrap().len() == 0,
        "work cannot have completed before release"
    );
    process.release().unwrap();
    assert!(
        process.wait_for_work(Duration::from_secs(30)).unwrap(),
        "final gate deadline"
    );
    let extraction = prepared.extract("test-process", Limits::default()).unwrap();
    for batch in extraction.records.chunks(256) {
        source.append(batch).unwrap();
    }
    source
        .close(json!({"records":extraction.records.len(),"warnings":extraction.warnings}))
        .unwrap();
    process.finish().unwrap();
    let outcome = process.wait(Duration::from_secs(30)).unwrap();
    assert!(outcome.success, "{outcome:?}");
    let report: Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
    assert_eq!(report["outcome"], "completed");
    let pixels = report["output"]["pixels"].as_array().unwrap();
    let expected = match fixture {
        "threaded-preview.py" => 32,
        "preview.py" | "preview.rb" => 64 * 64,
        "preview.cjs" | "preview.go" | "Preview.java" => 256 * 256,
        _ => panic!("unknown preview fixture {fixture}"),
    };
    assert_eq!(pixels.len(), expected, "{fixture}");
    for (i, pixel) in pixels.iter().enumerate() {
        assert_eq!(
            pixel.as_u64().unwrap(),
            ((((i & 255) * 3 + 7) ^ (i & 255)) & 255) as u64
        );
    }
    let bytes = fs::read(profile).unwrap();
    temp.close().unwrap();
    drop(source);
    drop(project);
    check_reopened(
        Project::open(data.path(), "runtime").unwrap(),
        run,
        kind,
        extraction,
    );
    (bytes, report)
}

fn check_reopened(
    reopened: Project,
    run: hunin_core::project::Reference,
    kind: RuntimeKind,
    extraction: Extraction,
) {
    let mut query = Query::new(run);
    query.source = Some("code".into());
    let mut restored = vec![];
    let mut cursor = None;
    loop {
        let page = reopened
            .query(&query, QueryLimits::default(), cursor.as_ref())
            .unwrap();
        for entry in page.records {
            restored.push(if let Some(record) = entry.record {
                record
            } else {
                let chunk = reopened.read_value(&entry.value, 0, 1024 * 1024).unwrap();
                assert!(chunk.next_offset.is_none());
                serde_json::from_slice(&chunk.bytes).unwrap()
            });
        }
        cursor = page.continuation;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(restored.len(), extraction.records.len());
    for (stored, original) in restored.iter().zip(&extraction.records) {
        assert_eq!(stored, original, "reopened record {}", original.id);
    }
    if kind == RuntimeKind::Go {
        let costs = hunin_runtimes::pprof::costs(&restored, "cpu", "nanoseconds").unwrap();
        assert!(
            costs
                .functions
                .iter()
                .any(|f| f.name == "main.resize" && f.inclusive_value > 0)
        );
    }
    assert!(
        reopened
            .sources(&query.run, QueryLimits::default(), None)
            .unwrap()
            .items[0]
            .closed
    );
}

fn run_to_exit(prepared: &PreparedRuntime, subject: &str) -> (Extraction, Value) {
    let mut process = PreparedProcess::spawn(&prepared.launch).unwrap();
    process.await_ready(Duration::from_secs(10)).unwrap();
    process.release().unwrap();
    let outcome = process.wait(Duration::from_secs(10)).unwrap();
    assert!(outcome.success, "{outcome:?}");
    let extraction = prepared.extract(subject, Limits::default()).unwrap();
    let report: Value = serde_json::from_slice(&fs::read(&prepared.report_path).unwrap()).unwrap();
    assert_eq!(report["outcome"], "completed");
    (extraction, report)
}
