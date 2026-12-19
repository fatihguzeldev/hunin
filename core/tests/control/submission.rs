use hunin_core::{
    control::{Controller, Investigation, NewRun, RunIntent, RunRequest, Submission},
    project::{Error, Project},
};
use serde_json::{Value, json};

fn request(p: &Project) -> RunRequest {
    let inv = p.create_investigation("i", "compile", json!({})).unwrap();
    RunRequest {
        project: p.binding(),
        request_id: Some(Project::new_id().unwrap()),
        intent: RunIntent::Capture {
            run: NewRun {
                investigation: Investigation::Existing(inv),
                label: None,
                conditions: json!({"input":"file"}),
            },
            arguments: json!({"program":"compile","options":["a","b"],"count":1}),
        },
    }
}

#[test]
fn a_replay_cannot_claim_dispatch_or_change_the_original_plan() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let request = request(&p);
    let c = Controller::new(p.clone());
    let before = p.revision().unwrap();
    let Submission::Accepted(first) = c.submit(request.clone()).unwrap() else {
        panic!()
    };
    let result = first.outcome;
    assert_eq!(result.run.id.len(), 32);
    assert_ne!(result.run.id, result.request.id);
    assert_eq!(p.revision().unwrap(), before + 1);
    let peer = Controller::new(Project::open_bound(dir.path(), &request.project).unwrap());
    let serialized = serde_json::to_string(&request).unwrap();
    let Submission::Accepted(second) = peer
        .submit(serde_json::from_str(&serialized).unwrap())
        .unwrap()
    else {
        panic!()
    };
    assert!(!second.newly_accepted);
    assert_eq!(second.outcome.run, result.run);
    assert!(matches!(
        peer.dispatch(&result.request),
        Err(Error::Conflict(_))
    ));
    for (k, v) in [
        ("program", json!("other")),
        ("options", json!(["b", "a"])),
        ("count", json!("1")),
    ] {
        let mut changed = request.clone();
        let RunIntent::Capture { arguments, .. } = &mut changed.intent else {
            panic!()
        };
        arguments[k] = v;
        assert!(matches!(c.submit(changed), Err(Error::Conflict(_))));
    }
    assert_eq!(p.revision().unwrap(), before + 1);
    c.dispatch(&result.request).unwrap();
    assert!(c.dispatch(&result.request).is_err());
}

#[test]
fn invalid_input_leaves_the_key_unclaimed_and_rejects_id_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let c = Controller::new(p.clone());
    let request = request(&p);
    let before = p.revision().unwrap();
    for invalid in ["", "123", &"A".repeat(32), &"z".repeat(32), &"a".repeat(33)] {
        let mut bad = request.clone();
        bad.request_id = Some(invalid.into());
        assert!(matches!(c.submit(bad), Err(Error::Invalid(_))));
    }
    for field in ["caller", "run_id"] {
        let mut wire = serde_json::to_value(&request).unwrap();
        wire[field] = json!("injected");
        assert!(serde_json::from_value::<RunRequest>(wire).is_err());
    }
    let mut wire = serde_json::to_value(&request).unwrap();
    wire["intent"]["run"]["id"] = json!("external");
    assert!(serde_json::from_value::<RunRequest>(wire).is_err());
    let mut missing = request.clone();
    missing.intent = RunIntent::Launch {
        run: p.reference("missing"),
        arguments: Value::Null,
    };
    assert!(matches!(c.submit(missing), Err(Error::NotFound(_))));
    let mut bad = request.clone();
    if let RunIntent::Capture { run, .. } = &mut bad.intent {
        run.label = Some("x".repeat(257));
    }
    assert!(matches!(c.submit(bad), Err(Error::Invalid(_))));
    assert_eq!(p.revision().unwrap(), before);
    assert!(matches!(c.submit(request), Ok(Submission::Accepted(_))));
}

#[test]
fn one_capture_per_run_and_only_targeted_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let c = Controller::new(p.clone());
    let mut create = request(&p);
    let RunIntent::Capture { run, .. } = create.intent else {
        panic!()
    };
    create.intent = RunIntent::Create { run };
    let Submission::Accepted(created) = c.submit(create).unwrap() else {
        panic!()
    };
    assert!(matches!(
        c.dispatch(&created.outcome.request),
        Err(Error::Conflict(_))
    ));
    let run = created.outcome.run;
    let launch = RunIntent::Launch {
        run: run.clone(),
        arguments: Value::Null,
    };
    let request = c
        .submit_known(&Project::new_id().unwrap(), launch.clone())
        .unwrap()
        .outcome
        .request;
    let other = p
        .create_run(&p.reference("i"), "other", Value::Null)
        .unwrap();
    let before = p.revision().unwrap();
    for intent in [
        launch.clone(),
        RunIntent::Finalize { run: run.clone() },
        RunIntent::Cancel {
            run: other.clone(),
            launch: request.clone(),
        },
    ] {
        assert!(matches!(
            c.submit_known(&Project::new_id().unwrap(), intent),
            Err(Error::Conflict(_))
        ));
    }
    assert_eq!(p.revision().unwrap(), before);
    let dispatched = c.dispatch(&request).unwrap();
    c.complete(&request, dispatched.generation, true, json!({}))
        .unwrap();
    assert!(matches!(
        c.submit_known(&Project::new_id().unwrap(), launch),
        Err(Error::Conflict(_))
    ));
    let settled = c
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Finalize { run: run.clone() },
        )
        .unwrap();
    assert_eq!(settled.outcome.run, run);
    let finalize = RunIntent::Finalize { run: other.clone() };
    let id = Project::new_id().unwrap();
    let effect = c.submit_known(&id, finalize.clone()).unwrap();
    assert!(effect.newly_accepted);
    assert!(!c.submit_known(&id, finalize).unwrap().newly_accepted);
    let dispatched = c.dispatch(&effect.outcome.request).unwrap();
    c.complete(
        &effect.outcome.request,
        dispatched.generation,
        true,
        json!({}),
    )
    .unwrap();
    assert!(p.register_target(&other, "late", json!({}), true).is_err());
}

#[test]
fn finalization_waits_for_a_dispatched_or_uncertain_capture_to_settle() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let controller = Controller::new(p.clone());
    let Submission::Accepted(accepted) = controller.submit(request(&p)).unwrap() else {
        panic!()
    };
    let key = accepted.outcome.request;
    let finalize = RunIntent::Finalize {
        run: accepted.outcome.run,
    };
    let id = Project::new_id().unwrap();
    controller.dispatch(&key).unwrap();
    assert!(matches!(
        controller.submit_known(&id, finalize.clone()),
        Err(Error::Conflict(_))
    ));
    drop(controller);
    drop(p);
    let recovered = Controller::new(Project::open(dir.path(), "p").unwrap());
    assert_eq!(recovered.lookup(&key).unwrap().state, "uncertain");
    assert!(matches!(
        recovered.submit_known(&id, finalize.clone()),
        Err(Error::Conflict(_))
    ));
    recovered
        .reconcile(&key, json!({"stopped":true}), true)
        .unwrap();
    assert!(
        recovered
            .submit_known(&id, finalize)
            .unwrap()
            .newly_accepted
    );
}

#[test]
fn only_the_attachment_owner_can_detach_and_replays_do_not_take_ownership() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let c = Controller::new(p.clone());
    let peer = Controller::new(Project::open_bound(dir.path(), &p.binding()).unwrap());
    let mut attach = request(&p);
    let RunIntent::Capture { run, .. } = attach.intent else {
        panic!()
    };
    attach.intent = RunIntent::Attach {
        run,
        arguments: json!({"instance":"a"}),
    };
    let Submission::Accepted(accepted) = c.submit(attach.clone()).unwrap() else {
        panic!()
    };
    let target = c.dispatch(&accepted.outcome.request).unwrap();
    let mut second = RunRequest {
        project: p.binding(),
        request_id: Some(Project::new_id().unwrap()),
        intent: RunIntent::Launch {
            run: target.run.clone(),
            arguments: Value::Null,
        },
    };
    let before = p.revision().unwrap();
    for intent in [
        RunIntent::Finalize {
            run: target.run.clone(),
        },
        RunIntent::Cancel {
            run: target.run.clone(),
            launch: target.request.clone(),
        },
    ] {
        assert!(matches!(
            c.submit_known(&Project::new_id().unwrap(), intent),
            Err(Error::Conflict(_))
        ));
    }
    assert!(matches!(c.submit(second.clone()), Err(Error::Conflict(_))));
    second.intent = RunIntent::Detach {
        run: target.run.clone(),
        attachment: target.request.clone(),
        cancel: false,
    };
    assert!(matches!(
        peer.submit(second.clone()),
        Err(Error::Conflict(_))
    ));
    assert_eq!(p.revision().unwrap(), before);
    let Submission::Accepted(stop) = c.submit(second.clone()).unwrap() else {
        panic!()
    };
    assert!(stop.newly_accepted);
    assert_eq!(stop.outcome.action, "stop");
    assert_eq!(stop.outcome.generation, target.generation + 1);
    assert_eq!(c.lookup(&target.request).unwrap().state, "uncertain");
    for request in [attach, second] {
        let Submission::Accepted(replay) = peer.submit(request).unwrap() else {
            panic!()
        };
        assert!(!replay.newly_accepted);
        assert_eq!(replay.outcome.run, target.run);
        assert!(matches!(
            peer.dispatch(&replay.outcome.request),
            Err(Error::Conflict(_))
        ));
    }
}

#[test]
fn a_peer_cannot_accept_cancellation_on_behalf_of_a_worker() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let owner = Controller::new(p.clone());
    let peer = Controller::new(Project::open_bound(dir.path(), &p.binding()).unwrap());
    let Submission::Accepted(launch) = owner.submit(request(&p)).unwrap() else {
        panic!()
    };
    let run = launch.outcome.run;
    let key = launch.outcome.request;
    let cancel = RunRequest {
        project: p.binding(),
        request_id: Some(Project::new_id().unwrap()),
        intent: RunIntent::Cancel {
            run: run.clone(),
            launch: key.clone(),
        },
    };
    assert!(matches!(
        peer.submit(cancel.clone()),
        Err(Error::Conflict(_))
    ));
    owner.dispatch(&key).unwrap();
    assert!(matches!(
        peer.submit(cancel.clone()),
        Err(Error::Conflict(_))
    ));
    let Submission::Accepted(first) = owner.submit(cancel.clone()).unwrap() else {
        panic!()
    };
    assert!(first.newly_accepted);
    let Submission::Accepted(replay) = peer.submit(cancel).unwrap() else {
        panic!()
    };
    assert!(!replay.newly_accepted);
    assert_eq!(replay.outcome.request, first.outcome.request);
}

#[test]
fn only_a_live_owner_can_attest_completion_or_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let owner = Controller::new(p.clone());
    let peer = Controller::new(Project::open_bound(dir.path(), &p.binding()).unwrap());
    let Submission::Accepted(launch) = owner.submit(request(&p)).unwrap() else {
        panic!()
    };
    let key = launch.outcome.request;
    let generation = owner.dispatch(&key).unwrap().generation;
    assert!(matches!(
        peer.complete(&key, generation, true, json!({})),
        Err(Error::Conflict(_))
    ));
    assert!(matches!(peer.interrupted(&key), Err(Error::Conflict(_))));
    owner.interrupted(&key).unwrap();
    let view = p.revision().unwrap();
    let evidence = json!({"cleanup":"confirmed"});
    assert!(matches!(
        peer.reconcile(&key, evidence.clone(), true),
        Err(Error::Conflict(_))
    ));
    let resolve = RunRequest {
        project: p.binding(),
        request_id: Some(Project::new_id().unwrap()),
        intent: RunIntent::Reconcile {
            request: key.clone(),
            generation,
            view,
            evidence: evidence.clone(),
            cleanup_complete: true,
        },
    };
    assert!(matches!(peer.submit(resolve), Err(Error::Conflict(_))));
    assert_eq!(p.revision().unwrap(), view);
    assert_eq!(peer.lookup(&key).unwrap().state, "uncertain");
    assert_eq!(
        owner.reconcile(&key, evidence, true).unwrap().state,
        "reconciled"
    );
}

#[test]
fn pending_cleanup_stays_with_the_live_owner_until_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let owner = Controller::new(p.clone());
    let peer = Controller::new(Project::open_bound(dir.path(), &p.binding()).unwrap());
    let Submission::Accepted(launch) = owner.submit(request(&p)).unwrap() else {
        panic!()
    };
    let key = launch.outcome.request;
    let generation = owner.dispatch(&key).unwrap().generation;
    owner.interrupted(&key).unwrap();
    let waiting = json!({"descriptor":"in use"});
    let done = json!({"descriptor":"closed"});
    owner.reconcile(&key, waiting.clone(), false).unwrap();
    let view = p.revision().unwrap();
    assert!(matches!(
        peer.reconcile(&key, done.clone(), true),
        Err(Error::Conflict(_))
    ));
    assert_eq!(p.revision().unwrap(), view);

    let reply = json!({"worker":"exited"});
    owner
        .complete(&key, generation, true, reply.clone())
        .unwrap();
    assert!(matches!(
        peer.reconcile(&key, done.clone(), true),
        Err(Error::Conflict(_))
    ));
    drop(owner);
    drop(p);

    let recovered = peer.lookup(&key).unwrap();
    assert_eq!(recovered.state, "uncertain");
    let details = recovered.result.unwrap();
    assert_eq!(details["interrupted"], true);
    assert_eq!(details["cleanup_pending"], true);
    assert_eq!(details["late_completion"], reply);
    assert_eq!(details["reconciliation"], waiting);
    assert_eq!(
        peer.reconcile(&key, done, true).unwrap().state,
        "reconciled"
    );
}

#[test]
fn a_large_late_reply_cannot_block_owner_recovery_or_lose_its_history() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let owner = Controller::new(p.clone());
    let Submission::Accepted(launch) = owner.submit(request(&p)).unwrap() else {
        panic!()
    };
    let key = launch.outcome.request;
    let generation = owner.dispatch(&key).unwrap().generation;
    owner.interrupted(&key).unwrap();
    let reply = json!("x".repeat(hunin_core::project::MAX_VALUE_BYTES - 160));
    owner
        .complete(&key, generation, false, reply.clone())
        .unwrap();
    let view = p.revision().unwrap();
    drop(owner);
    drop(p);

    let reopened = Project::open(dir.path(), "p").unwrap();
    let outcome = Controller::new(reopened.clone()).lookup(&key).unwrap();
    let details = outcome.result.unwrap();
    assert_eq!(details["cleanup_pending"], true);
    assert_eq!(details["previous_result_view"], view);
    let store = hunin_core::knowledge::Store::new(reopened);
    let prior = store
        .resolve(&json!({"kind":"request","id":key.id,"view":view}))
        .unwrap();
    assert_eq!(prior["result"]["late_completion"], reply);
}

#[test]
fn a_create_only_receipt_has_no_effect_to_reconcile() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "p").unwrap();
    let controller = Controller::new(p.clone());
    let mut create = request(&p);
    let RunIntent::Capture { run, .. } = create.intent else {
        panic!()
    };
    create.intent = RunIntent::Create { run };
    let Submission::Accepted(created) = controller.submit(create).unwrap() else {
        panic!()
    };
    let view = p.revision().unwrap();
    let key = created.outcome.request;
    let evidence = json!({"process":"absent"});
    assert!(matches!(
        controller.reconcile(&key, evidence.clone(), true),
        Err(Error::Conflict(_))
    ));
    let resolve = RunRequest {
        project: p.binding(),
        request_id: Some(Project::new_id().unwrap()),
        intent: RunIntent::Reconcile {
            request: key,
            generation: created.outcome.generation,
            view,
            evidence,
            cleanup_complete: true,
        },
    };
    let rejected = controller.submit(resolve).unwrap_err();
    assert!(matches!(rejected, Error::Conflict(_)), "{rejected}");
    assert_eq!(p.revision().unwrap(), view);
}
