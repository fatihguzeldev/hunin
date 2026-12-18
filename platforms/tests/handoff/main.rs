mod code;
mod events;
#[path = "../support/toolchain.rs"]
mod toolchain;

use code::Code;
use events::{expected, ingest_events, instrumentation};
use hunin_core::{
    control::{Action, Controller, RequestId},
    execution::PreparedLaunch,
    project::Project,
    query::{Context, Direction, FieldFilter, Origin, Query, QueryLimits, Relationship},
};
use hunin_platforms::{
    inspect_process,
    native::{
        control::{OwnedScope, spawn_prepared},
        coverage::sha256,
    },
    read_resources,
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};
use toolchain::{checked, executable};

#[test]
#[ignore = "selected native host compiler/profiler environment; Linux requires PERFMON, macOS matching rust llvm-tools"]
fn explicit_thread_and_process_handoffs_survive_reopen_without_attributing_unlinked_work() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::create(root.path(), "handoff").unwrap();
    let investigation = project
        .create_investigation("i", "native handoffs", json!({}))
        .unwrap();
    let run=project.create_run(&investigation,"run",json!({
        "source": "instrumented native handoff plus independent code and resource collectors",
        "platform": std::env::consts::OS,
        "architecture": std::env::consts::ARCH
    })).unwrap();
    let controller = Controller::new(project.clone());
    let key = RequestId {
        project: project.id().into(),
        caller: "agent".into(),
        id: "launch".into(),
    };
    controller
        .accept(
            &key,
            &run,
            Action::Launch,
            json!({
                "fixture": "native thread/process handoff",
                "owned_scope": "process group/job including launched child"
            }),
        )
        .unwrap();
    let launch_request = controller.dispatch(&key).unwrap();
    let area = tempfile::Builder::new()
        .prefix("handoff-")
        .tempdir_in(project.directory().join("tmp"))
        .unwrap();
    let binary = area.path().join(if cfg!(windows) {
        "handoff.exe"
    } else {
        "handoff"
    });
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/handoff.rs");
    let mut compiler = Command::new(executable("rustc"));
    compiler.args([
        "--edition=2024",
        "-g",
        "-C",
        "opt-level=1",
        "-C",
        "force-frame-pointers=yes",
    ]);
    if cfg!(target_os = "macos") {
        compiler.args(["-C", "instrument-coverage", "--cfg", "hunin_coverage"]);
    }
    if cfg!(target_os = "linux") {
        compiler.args(["-C", "link-arg=-Wl,--build-id=sha1"]);
    }
    checked(compiler.arg(&source).arg("-o").arg(&binary), area.path());
    let binary_hash = sha256(&binary).unwrap();
    let compiler_version = checked(
        Command::new(executable("rustc")).args(["--version", "--verbose"]),
        area.path(),
    );
    project
        .add_context(
            &run,
            Context {
                id: "build".into(),
                subject: "fixture".into(),
                origin: Origin::Contributed,
                value: json!({
                    "binary_sha256": binary_hash,
                    "source_sha256": sha256(&source).unwrap(),
                    "compiler": compiler_version
                }),
                corrects: None,
            },
        )
        .unwrap();
    let launch = PreparedLaunch {
        program: binary.clone(),
        args: vec![area.path().display().to_string()],
        directory: area.path().into(),
        environment: BTreeMap::from([(
            "LLVM_PROFILE_FILE".into(),
            area.path().join("parent.profraw").display().to_string(),
        )]),
        stdout_limit: 65536,
    };
    let mut process = spawn_prepared(&launch, OwnedScope::ProcessGroup).unwrap();
    process.await_ready(Duration::from_secs(10)).unwrap();
    let parent = inspect_process(process.id()).unwrap();
    let child_pid: u32 = std::fs::read_to_string(area.path().join("child.pid"))
        .unwrap()
        .parse()
        .unwrap();
    let child = inspect_process(child_pid).unwrap();
    #[cfg(unix)]
    assert_eq!(
        unsafe { libc::getpgid(child_pid as i32) },
        parent.pid as i32
    );
    let mut sources = Vec::new();
    let mut first = Vec::new();
    let mut targets = Vec::new();
    for (name, instance) in [("parent", &parent), ("child", &child)] {
        let target = project
            .register_target(&run, name, serde_json::to_value(instance).unwrap(), true)
            .unwrap();
        let snapshot = read_resources(instance).unwrap();
        let source = project
            .register_source(
                &run,
                hunin_platforms::recording::resource_definition(
                    &format!("{name}-resources"),
                    target.clone(),
                    &snapshot,
                ),
            )
            .unwrap();
        source
            .append(&[snapshot.to_record("0", name).unwrap()])
            .unwrap();
        source
            .ready(json!({"before_go":true,"instance":instance}))
            .unwrap();
        sources.push(source);
        first.push(snapshot);
        targets.push(target);
    }
    let mut parent_code = Code::start(
        &project,
        &run,
        targets[0].clone(),
        &parent,
        &binary,
        area.path(),
    );
    let mut child_code = Code::start(
        &project,
        &run,
        targets[1].clone(),
        &child,
        &binary,
        area.path(),
    );
    let events = project
        .register_source(&run, instrumentation(parent.pid, child.pid))
        .unwrap();
    events
        .ready(json!({"basis":"instrumentation journal initialized before GO"}))
        .unwrap();
    process.release().unwrap();
    project
        .add_context(
            &run,
            Context {
                id: "live-context".into(),
                subject: "batch".into(),
                origin: Origin::Contributed,
                value: json!({
                    "description": "agent-selected batch; unrelated sibling deliberately excluded"
                }),
                corrects: None,
            },
        )
        .unwrap();
    let mut seen = BTreeMap::new();
    let start = Instant::now();
    let mut sample = 1;
    let mut durable_live = false;
    while !process.work_complete().unwrap() {
        assert!(start.elapsed() < Duration::from_secs(20));
        ingest_events(
            &events,
            &area.path().join("events.jsonl"),
            parent.pid,
            child.pid,
            &mut seen,
        );
        if seen.contains_key("batch") {
            assert_eq!(
                project.record(&events.record_ref("batch"), None).unwrap(),
                seen["batch"]
            );
            durable_live = true;
        }
        for (index, instance) in [&parent, &child].into_iter().enumerate() {
            let reading = read_resources(instance).unwrap();
            sources[index]
                .append(&[reading
                    .to_record(
                        &sample.to_string(),
                        if index == 0 { "parent" } else { "child" },
                    )
                    .unwrap()])
                .unwrap();
        }
        sample += 1;
        parent_code.poll();
        child_code.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    ingest_events(
        &events,
        &area.path().join("events.jsonl"),
        parent.pid,
        child.pid,
        &mut seen,
    );
    assert!(
        durable_live,
        "at least batch observation must be durable before work completes"
    );
    assert_eq!(seen.len(), 4);
    let (parent_source, parent_records) = parent_code.finish("parent", area.path());
    let (child_source, child_records) = child_code.finish("child", area.path());
    let thread = code::find(&parent_records, "thread_work");
    let child_work = code::find(&child_records, "process_work");
    let noise = code::find(&parent_records, "unrelated_work");
    assert_eq!(seen["thread-work"].payload["value"], expected(1));
    assert_eq!(seen["unrelated"].payload["value"], expected(2));
    assert_eq!(seen["process-work"].payload["value"], expected(3));
    let thread_time = seen["thread-work"].time.as_ref().unwrap();
    let noise_time = seen["unrelated"].time.as_ref().unwrap();
    assert_eq!(thread_time.clock, noise_time.clock);
    assert!(
        thread_time.start.max(noise_time.start) + 2_000_000
            < thread_time.end.unwrap().min(noise_time.end.unwrap()) - 2_000_000,
        "unrelated work actually overlaps, beyond stated timestamp uncertainty"
    );
    for id in ["thread-work", "process-work"] {
        let value = &seen[id].payload;
        assert_eq!(value["parent"], "batch");
        assert!(value["token"].as_str().unwrap().starts_with("batch:"));
        project
            .add_relationship(
                &run,
                Relationship {
                    id: format!("handoff-{id}"),
                    from: events.record_ref("batch"),
                    to: events.record_ref(id),
                    kind: "explicit-work-handoff".into(),
                    origin: Origin::Instrumented,
                    corrects: None,
                    metadata: json!({"token":value["token"],"handoff":value["handoff"]}),
                },
            )
            .unwrap();
        assert_eq!(
            project
                .relationships(
                    &events.record_ref(id),
                    Direction::Reverse,
                    None,
                    QueryLimits::default(),
                    None
                )
                .unwrap()
                .relationships
                .len(),
            1
        );
    }
    for (operation, source, code) in [
        ("thread-work", &parent_source, thread),
        ("process-work", &child_source, child_work),
    ] {
        let scope = "known function in that process's measured run; aggregate evidence does not imply exclusive cpu ownership";
        project
            .add_relationship(
                &run,
                Relationship {
                    id: format!("code-{operation}"),
                    from: events.record_ref(operation),
                    to: source.record_ref(&code.id),
                    kind: "corroborated-function-in-process-run".into(),
                    origin: Origin::Contributed,
                    corrects: None,
                    metadata: json!({"scope": scope}),
                },
            )
            .unwrap();
        assert_eq!(
            project
                .relationships(
                    &events.record_ref(operation),
                    Direction::Forward,
                    None,
                    QueryLimits::default(),
                    None
                )
                .unwrap()
                .relationships
                .len(),
            1
        );
        assert_eq!(
            project
                .relationships(
                    &source.record_ref(&code.id),
                    Direction::Reverse,
                    None,
                    QueryLimits::default(),
                    None
                )
                .unwrap()
                .relationships
                .len(),
            1
        );
    }
    assert_eq!(
        project
            .relationships(
                &events.record_ref("batch"),
                Direction::Forward,
                None,
                QueryLimits::default(),
                None
            )
            .unwrap()
            .relationships
            .len(),
        2
    );
    assert!(
        project
            .relationships(
                &events.record_ref("unrelated"),
                Direction::Reverse,
                None,
                QueryLimits::default(),
                None
            )
            .unwrap()
            .relationships
            .is_empty()
    );
    assert!(
        project
            .relationships(
                &parent_source.record_ref(&noise.id),
                Direction::Reverse,
                None,
                QueryLimits::default(),
                None
            )
            .unwrap()
            .relationships
            .is_empty()
    );
    for (index, instance) in [&parent, &child].into_iter().enumerate() {
        let last = read_resources(instance).unwrap();
        assert!(
            last.user_cpu.nanoseconds().unwrap() + last.system_cpu.nanoseconds().unwrap()
                > first[index].user_cpu.nanoseconds().unwrap()
                    + first[index].system_cpu.nanoseconds().unwrap()
        );
        sources[index]
            .append(&[last
                .to_record("final", if index == 0 { "parent" } else { "child" })
                .unwrap()])
            .unwrap();
        sources[index]
            .close(json!({
                "complete": true,
                "scope": "one process all threads; no exclusive attribution to linked operation"
            }))
            .unwrap();
    }
    events.close(json!({"complete":true})).unwrap();
    let retained = vec![
        (events.record_ref("batch"), seen["batch"].clone()),
        (
            events.record_ref("thread-work"),
            seen["thread-work"].clone(),
        ),
        (
            events.record_ref("process-work"),
            seen["process-work"].clone(),
        ),
        (events.record_ref("unrelated"), seen["unrelated"].clone()),
        (parent_source.record_ref(&thread.id), thread.clone()),
        (child_source.record_ref(&child_work.id), child_work.clone()),
    ];
    process.finish().unwrap();
    assert!(process.wait(Duration::from_secs(5)).unwrap().success);
    controller
        .complete(
            &key,
            launch_request.generation,
            true,
            json!({
                "application_outcome": "completed",
                "resources_and_code": "both stable target instances",
                "linked_operations": 2,
                "unlinked_operations": 1
            }),
        )
        .unwrap();
    drop(area);
    drop(parent_source);
    drop(child_source);
    drop(events);
    drop(sources);
    drop(controller);
    drop(project);
    let reopened = Project::open(root.path(), "handoff").unwrap();
    for (reference, record) in &retained {
        assert_eq!(reopened.record(reference, None).unwrap(), *record);
    }
    assert_eq!(
        reopened
            .relationships(
                &retained[0].0,
                Direction::Forward,
                None,
                QueryLimits::default(),
                None
            )
            .unwrap()
            .relationships
            .len(),
        2
    );
    let source = reopened.source(&run, "instrumentation").unwrap();
    assert_eq!(source.append(&[retained[1].1.clone()]).unwrap().replayed, 1);
    let mut query = Query::new(run);
    query.source = Some("instrumentation".into());
    query.fields.push(FieldFilter {
        name: "value".into(),
        value: seen["thread-work"].payload["value"].clone(),
    });
    assert_eq!(
        reopened
            .query(&query, QueryLimits::default(), None)
            .unwrap()
            .records
            .len(),
        1
    );
    assert_eq!(
        std::fs::read_dir(reopened.directory().join("tmp"))
            .unwrap()
            .count(),
        0
    );
}
