use hunin_core::control::{Action, Controller, RequestId};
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
    let key = RequestId {
        project: p.id().into(),
        caller: "agent".into(),
        id: "known-before-launch".into(),
    };
    (p.clone(), Controller::new(p), r, key)
}

#[test]
fn crash_worker() {
    let Some(root) = std::env::var_os("HUNIN_CRASH_TEST_ROOT") else {
        return;
    };
    let point = std::env::var("HUNIN_CRASH_TEST_POINT").unwrap();
    let (p, c, r, key) = prepare(std::path::Path::new(&root));
    if point == "before_intent" {
        std::process::exit(77)
    }
    c.accept(&key, &r, Action::Launch, json!({"program":"fixture"}))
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
            .args(["--exact", "crash_worker", "--nocapture"])
            .env("HUNIN_CRASH_TEST_ROOT", root.path())
            .env("HUNIN_CRASH_TEST_POINT", point)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(77), "{point}");
        let (_p, c, r, key) = prepare(root.path());
        let accepted = c
            .accept(&key, &r, Action::Launch, json!({"program":"fixture"}))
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
    let b = RequestId {
        id: "other".into(),
        ..a.clone()
    };
    let other = Controller::new(second.clone());
    first.accept(&a, &run, Action::Launch, json!({})).unwrap();
    first.dispatch(&a).unwrap();
    other.accept(&b, &run, Action::Launch, json!({})).unwrap();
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
        .register_capture_source(&run, definition("two"), &b)
        .unwrap();
    live.ready(json!({})).unwrap();
    assert_eq!(other.lookup(&a).unwrap().state, "dispatched");
    drop(s);
    drop(first);
    drop(one);

    // A recycled lock must never become evidence of life for its old owner.
    let stale = second.source(&run, "one").unwrap();
    assert!(matches!(
        stale.report_gap("late", json!({})),
        Err(hunin_core::project::Error::Closed)
    ));
    let next = Project::open(dir.path(), "crash-project").unwrap();
    let next_control = Controller::new(next.clone());
    let c = RequestId {
        id: "next".into(),
        ..a.clone()
    };
    next_control
        .accept(&c, &run, Action::Launch, json!({}))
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
