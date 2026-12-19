use hunin_core::control::{Controller, RequestId, RunIntent};
use hunin_core::project::Project;
use serde_json::json;
use std::io::Write;

fn prepare(
    path: &std::path::Path,
) -> (
    Project,
    Controller,
    hunin_core::project::Reference,
    RequestId,
) {
    let p = Project::create(path, "crash-project").unwrap();
    let i = p
        .create_investigation("i", "crash recovery", json!({}))
        .unwrap();
    let r = p.create_run(&i, "r", json!({})).unwrap();
    let controller = Controller::new(p.clone());
    let key = controller
        .request_key("0123456789abcdef0123456789abcdef")
        .unwrap();
    (p, controller, r, key)
}

#[test]
#[ignore = "child process for crash recovery tests"]
fn crash_worker() {
    let root = std::env::var_os("HUNIN_CRASH_TEST_ROOT").expect("missing parent fixture");
    let point = std::env::var("HUNIN_CRASH_TEST_POINT").unwrap();
    let (p, c, r, key) = prepare(std::path::Path::new(&root));
    if point == "before_intent" {
        std::process::exit(77)
    }
    c.submit_known(
        &key.id,
        RunIntent::Launch {
            run: r.clone(),
            arguments: json!({"program":"fixture"}),
        },
    )
    .unwrap();
    if point == "after_intent" {
        std::process::exit(77)
    }
    let dispatched = c.dispatch(&key).unwrap();
    if point == "after_dispatch" {
        std::process::exit(77)
    }
    let mut effect = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::path::Path::new(&root).join("independent-effect-ledger"))
        .unwrap();
    effect.write_all(b"effect\n").unwrap();
    effect.sync_all().unwrap();
    if point == "after_effect" {
        std::process::exit(77)
    }
    c.complete(
        &key,
        dispatched.generation,
        true,
        json!({"effect":"observed"}),
    )
    .unwrap();
    drop(p);
    std::process::exit(77)
}

#[test]
fn interruption_at_every_effect_barrier_never_redispatches_an_accepted_request() {
    for point in [
        "before_intent",
        "after_intent",
        "after_dispatch",
        "after_effect",
        "after_result",
    ] {
        let root = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "recovery::crash_worker",
                "--nocapture",
            ])
            .env("HUNIN_CRASH_TEST_ROOT", root.path())
            .env("HUNIN_CRASH_TEST_POINT", point)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(77), "{point}");
        let (_p, c, r, key) = prepare(root.path());
        let accepted = c
            .submit_known(
                &key.id,
                RunIntent::Launch {
                    run: r.clone(),
                    arguments: json!({"program":"fixture"}),
                },
            )
            .unwrap();
        assert_eq!(accepted.newly_accepted, point == "before_intent", "{point}");
        assert_eq!(
            c.lookup(&key).unwrap().arguments,
            json!({"program":"fixture"})
        );
        if matches!(point, "after_dispatch" | "after_effect") {
            assert!(c.dispatch(&key).is_err(), "{point}");
            let recovered = c.lookup(&key).unwrap();
            assert_eq!(recovered.state, "uncertain");
            assert_eq!(recovered.result.unwrap()["interrupted"], true);
        }
        if point == "after_intent" {
            assert_eq!(c.lookup(&key).unwrap().state, "cancelled");
        }
        if point == "after_result" {
            assert_eq!(c.lookup(&key).unwrap().state, "succeeded");
        }
        let effects = std::fs::read_to_string(root.path().join("independent-effect-ledger"))
            .unwrap_or_default();
        assert_eq!(
            effects.lines().count(),
            usize::from(matches!(point, "after_effect" | "after_result")),
            "{point}"
        );
    }
}

#[test]
fn reusing_a_dead_session_slot_preserves_live_owners_and_rejects_source_takeover() {
    use hunin_core::records::SourceDefinition;
    let dir = tempfile::tempdir().unwrap();
    let (one, first, run, a) = prepare(dir.path());
    let second = Project::open(dir.path(), "crash-project").unwrap();
    let other_run = second
        .create_run(&second.reference("i"), "other", json!({}))
        .unwrap();
    let b = RequestId {
        id: Project::new_id().unwrap(),
        ..a.clone()
    };
    let other = Controller::new(second.clone());
    first
        .submit_known(
            &a.id,
            RunIntent::Launch {
                run: run.clone(),
                arguments: json!({}),
            },
        )
        .unwrap();
    first.dispatch(&a).unwrap();
    other
        .submit_known(
            &b.id,
            RunIntent::Launch {
                run: other_run.clone(),
                arguments: json!({}),
            },
        )
        .unwrap();
    other.dispatch(&b).unwrap();
    let definition = |id: &str| SourceDefinition {
        id: id.into(),
        target: None,
        schemas: vec![],
        clocks: vec![],
        interpretation: "external".into(),
        metadata: json!({}),
    };
    let s = one
        .register_capture_source(&run, definition("one"), &a)
        .unwrap();
    let registered = one.revision().unwrap();
    one.register_capture_source(&run, definition("one"), &a)
        .unwrap();
    let mut changed = definition("one");
    changed.metadata = json!({"changed": true});
    assert!(one.register_capture_source(&run, changed, &a).is_err());
    assert_eq!(one.revision().unwrap(), registered);
    assert_eq!(s.definition().unwrap(), definition("one"));
    s.ready(json!({})).unwrap();
    assert!(
        second
            .register_capture_source(&run, definition("one"), &b)
            .is_err()
    );
    assert!(
        second
            .register_capture_source(&run, definition("foreign"), &a)
            .is_err()
    );
    second
        .register_source(&run, definition("independent"))
        .unwrap();
    assert!(
        one.register_capture_source(&run, definition("independent"), &a)
            .is_err()
    );
    let live = second
        .register_capture_source(&other_run, definition("two"), &b)
        .unwrap();
    live.ready(json!({})).unwrap();
    assert_eq!(other.lookup(&a).unwrap().state, "dispatched");
    drop(s);
    drop(first);
    drop(one);

    // a recycled lock must never become evidence of life for its old owner.
    let stale = second.source(&run, "one").unwrap();
    assert!(matches!(
        stale.report_gap("late", json!({})),
        Err(hunin_core::project::Error::Closed)
    ));
    let next = Project::open(dir.path(), "crash-project").unwrap();
    let next_control = Controller::new(next.clone());
    let next_run = next
        .create_run(&next.reference("i"), "next", json!({}))
        .unwrap();
    let c = RequestId {
        id: Project::new_id().unwrap(),
        ..a.clone()
    };
    next_control
        .submit_known(
            &c.id,
            RunIntent::Launch {
                run: next_run,
                arguments: json!({}),
            },
        )
        .unwrap();
    next_control.dispatch(&c).unwrap();
    assert_eq!(other.lookup(&a).unwrap().state, "uncertain");
    assert!(next.source(&run, "one").unwrap().status().unwrap().closed);
    assert_eq!(next_control.lookup(&b).unwrap().state, "dispatched");
    assert!(!live.status().unwrap().closed);
    assert!(
        !next
            .source(&run, "independent")
            .unwrap()
            .status()
            .unwrap()
            .closed
    );
    assert_eq!(other.lookup(&c).unwrap().state, "dispatched");
    assert!(
        next.register_capture_source(&run, definition("one"), &c)
            .is_err()
    );
}

#[test]
fn a_delayed_control_result_preserves_the_interruption_and_scratch_locator() {
    let dir = tempfile::tempdir().unwrap();
    let (project, control, run, key) = prepare(dir.path());
    control
        .submit_known(
            &key.id,
            RunIntent::Launch {
                run: run.clone(),
                arguments: json!({}),
            },
        )
        .unwrap();
    let dispatched = control.dispatch(&key).unwrap();
    let scratch = tempfile::tempdir_in(project.directory().join("tmp")).unwrap();
    control
        .bind_capture_directory(&key, scratch.path())
        .unwrap();
    let observer = Controller::new(Project::open(dir.path(), "crash-project").unwrap());
    drop(control);
    drop(project);
    let late = observer
        .complete(
            &key,
            dispatched.generation,
            true,
            json!({"producer_replied":true}),
        )
        .unwrap();
    assert_eq!(late.state, "uncertain");
    let details = late.result.unwrap();
    assert_eq!(details["interrupted"], true);
    assert_eq!(details["collection_complete"], false);
    assert_eq!(details["late_completion"]["producer_replied"], true);
    assert_eq!(details["temporary_area"], json!(scratch.path()));
    let pending = observer
        .reconcile(&key, json!({"waiting":true}), false)
        .unwrap();
    assert_eq!(
        pending.result.unwrap()["temporary_area"],
        json!(scratch.path())
    );
    scratch.close().unwrap();
    let closed = observer
        .reconcile(&key, json!({"scratch_removed":true}), true)
        .unwrap();
    assert_eq!(closed.state, "reconciled");
    assert_eq!(
        closed.result.unwrap()["temporary_area"],
        serde_json::Value::Null
    );
    assert_eq!(
        observer.run_state(&run).unwrap()["has_interrupted_capture"],
        true
    );
}

#[test]
fn replay_uses_canonical_arguments_and_keeps_the_terminal_fence() {
    let dir = tempfile::tempdir().unwrap();
    let (project, control, run, key) = prepare(dir.path());
    assert_eq!(
        control.run_state(&run).unwrap(),
        json!({
            "generation":1, "terminal":null, "has_interrupted_capture":false
        })
    );
    let args = json!({"offset":-0.0, "threads":4});
    control
        .submit_known(
            &key.id,
            RunIntent::Launch {
                run: run.clone(),
                arguments: args,
            },
        )
        .unwrap();
    let cancel = RequestId {
        id: Project::new_id().unwrap(),
        ..key.clone()
    };
    control
        .submit_known(
            &cancel.id,
            RunIntent::Cancel {
                run: run.clone(),
                launch: key.clone(),
            },
        )
        .unwrap();
    let view = project.revision().unwrap();

    let retry = control
        .submit_known(
            &key.id,
            RunIntent::Launch {
                run: run.clone(),
                arguments: json!({"threads":4,"offset":-0.0}),
            },
        )
        .unwrap();
    assert!(!retry.newly_accepted);
    assert_eq!(retry.outcome.state, "cancelled");
    assert_eq!(retry.outcome.generation, 1);
    for intent in [
        RunIntent::Finalize { run: run.clone() },
        RunIntent::Launch {
            run: run.clone(),
            arguments: json!({"offset":0.0,"threads":4}),
        },
    ] {
        assert!(matches!(
            control.submit_known(&key.id, intent),
            Err(hunin_core::project::Error::Conflict(_))
        ));
    }
    assert_eq!(
        control.run_state(&run).unwrap(),
        json!({
            "generation":2, "terminal":"cancel:accepted", "has_interrupted_capture":false
        })
    );
    assert_eq!(project.revision().unwrap(), view);
}

#[test]
fn readers_observe_the_last_dispatch_until_a_writer_recovers_it() {
    let dir = tempfile::tempdir().unwrap();
    let (project, controller, run, key) = prepare(dir.path());
    controller
        .submit_known(
            &key.id,
            RunIntent::Launch {
                run: run.clone(),
                arguments: json!({}),
            },
        )
        .unwrap();
    controller.dispatch(&key).unwrap();
    let binding = project.binding();
    let dispatched = project.revision().unwrap();
    drop(controller);
    drop(project);

    let reader = Project::open_read_only(dir.path(), &binding).unwrap();
    let observer = Controller::new(reader.clone());
    assert_eq!(observer.launch_for_run(&run).unwrap().state, "dispatched");
    assert_eq!(observer.lookup(&key).unwrap().state, "dispatched");
    assert_eq!(reader.revision().unwrap(), dispatched);

    let writer = Project::open(dir.path(), &key.project).unwrap();
    assert!(writer.revision().unwrap() > dispatched);
    let recovered = observer.lookup(&key).unwrap();
    assert_eq!(recovered.state, "uncertain");
    assert_eq!(recovered.result.unwrap()["interrupted"], true);
}
