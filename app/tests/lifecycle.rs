#[path = "lifecycle/control.rs"]
mod control;
#[cfg(unix)]
#[path = "lifecycle/detached.rs"]
mod detached;
#[path = "lifecycle/outcomes.rs"]
mod outcomes;
#[cfg(any(unix, windows))]
#[path = "lifecycle/scratch.rs"]
mod scratch;

use hunin_app::{BeginCapture, CapturePlan};
use hunin_core::control::{Controller, RequestId};
use hunin_core::project::Project;
use hunin_core::query::{Query, QueryLimits};
use hunin_core::records::SourceDefinition;
use hunin_runtimes::RuntimeKind;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

fn plan(project: &Project, workload: &Path) -> CapturePlan {
    let investigation = project
        .create_investigation("i", "lifecycle", json!({}))
        .unwrap();
    let run = project.create_run(&investigation, "r", json!({})).unwrap();
    CapturePlan {
        request: RequestId {
            project: project.id().into(),
            caller: "agent".into(),
            id: "capture".into(),
        },
        run,
        runtime: RuntimeKind::CPython,
        executable: PathBuf::from(
            std::env::var_os("HUNIN_PYTHON").expect("set selected HUNIN_PYTHON"),
        ),
        workload: workload.into(),
        conditions: json!({}),
        environment: std::collections::BTreeMap::new(),
        read_paths: vec![],
        write_paths: vec![],
        xdebug_extension: None,
    }
}

#[test]
fn interrupted_capture_worker() {
    let Some(root) = std::env::var_os("HUNIN_CAPTURE_CRASH_ROOT").map(PathBuf::from) else {
        return;
    };
    let project = Project::open(&root, "p").unwrap();
    let BeginCapture::Started(_capture) =
        hunin_app::begin(project.clone(), plan(&project, &root.join("work.py"))).unwrap()
    else {
        panic!("fresh capture");
    };
    println!("capture-ready");
    use std::io::Write;
    std::io::stdout().flush().unwrap();
    let mut command = String::new();
    std::io::stdin().read_line(&mut command).unwrap();
    assert_eq!(command.trim(), "crash");
    std::process::exit(77);
}

#[test]
#[ignore = "requires selected HUNIN_PYTHON"]
fn an_interrupted_owner_closes_only_its_sources_and_preserves_committed_records() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    let root = tempfile::tempdir().unwrap();
    let p = Project::create(root.path(), "p").unwrap();
    let workload = root.path().join("work.py");
    fs::write(&workload, "def run(): return 1\n").unwrap();
    let capture_plan = plan(&p, &workload);
    let run = capture_plan.run;
    let request = capture_plan.request;
    let independent = p
        .register_source(
            &run,
            SourceDefinition {
                id: "independent".into(),
                target: None,
                schemas: vec![],
                clocks: vec![],
                interpretation: "external".into(),
                metadata: json!({}),
            },
        )
        .unwrap();
    independent.ready(json!({})).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "interrupted_capture_worker", "--nocapture"])
        .env("HUNIN_CAPTURE_CRASH_ROOT", root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    assert!(
        stdout
            .lines()
            .map_while(Result::ok)
            .any(|line| line.trim() == "capture-ready")
    );
    let live_reader = Project::open(root.path(), "p").unwrap();
    let controller = Controller::new(live_reader.clone());
    assert_eq!(controller.lookup(&request).unwrap().state, "dispatched");
    let sources = live_reader
        .sources(&run, QueryLimits::default(), None)
        .unwrap()
        .items;
    assert_eq!(sources.len(), 3);
    assert!(sources.iter().all(|source| source.ready && !source.closed));
    let first = live_reader
        .query(&Query::new(run.clone()), QueryLimits::default(), None)
        .unwrap()
        .records[0]
        .reference
        .clone();
    child.stdin.take().unwrap().write_all(b"crash\n").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(77));

    // status on a reader that was open during the crash must also recover.
    let owned = sources.iter().find(|s| s.id != "independent").unwrap();
    let status = live_reader
        .source(&run, &owned.id)
        .unwrap()
        .status()
        .unwrap();
    assert!(status.closed && status.cutoff.is_some());
    assert_eq!(status.outcome.unwrap()["interrupted"], true);
    let after = Project::open(root.path(), "p").unwrap();
    let BeginCapture::Existing(retry) =
        hunin_app::begin(after.clone(), plan(&after, &workload)).unwrap()
    else {
        panic!("retry relaunched workload")
    };
    assert_eq!(retry.state, "uncertain");
    assert_eq!(
        controller.run_state(&run).unwrap()["has_interrupted_capture"],
        true
    );
    let outcome = retry.result.unwrap();
    assert_eq!(outcome["collection_complete"], false);
    assert_eq!(outcome["cleanup_pending"], true);
    let scratch = Path::new(outcome["temporary_area"].as_str().unwrap());
    assert!(scratch.starts_with(p.directory().join("tmp")) && scratch.is_dir());
    for source in after
        .sources(&run, QueryLimits::default(), None)
        .unwrap()
        .items
    {
        assert_eq!(source.closed, source.id != "independent");
        if source.closed {
            assert_eq!(
                after
                    .source(&run, &source.id)
                    .unwrap()
                    .status()
                    .unwrap()
                    .outcome
                    .unwrap()["complete"],
                false
            );
        }
    }
    assert_eq!(
        after.record(&first, None).unwrap().schema,
        "platform.process_resources"
    );
    independent.report_gap("still-live", json!({})).unwrap();
}
