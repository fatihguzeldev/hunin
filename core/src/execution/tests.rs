use super::*;
use std::collections::BTreeMap;

fn fixture(script: &str, limit: usize) -> PreparedProcess {
    PreparedProcess::spawn(&PreparedLaunch {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        directory: "/".into(),
        environment: BTreeMap::new(),
        stdout_limit: limit,
    })
    .unwrap()
}

#[test]
fn gate_prevents_work_before_source_readiness_and_bounds_output() {
    let mut p = fixture(
        "printf 'HUNIN_READY\\n'; read gate; test \"$gate\" = HUNIN_GO || exit 17; printf '123456789'",
        4,
    );
    assert!(p.release().is_err());
    p.await_ready(Duration::from_secs(2)).unwrap();
    p.release().unwrap();
    let result = p.wait(Duration::from_secs(2)).unwrap();
    assert!(result.success);
    assert_eq!(result.stdout, b"1234");
    assert!(result.stdout_truncated);
    assert!(!result.cleanup_pending);
    assert!(result.measured_elapsed.is_some());
}

#[test]
fn terminal_cancel_fences_release_and_kills_only_owned_child() {
    let mut p = fixture(
        "printf 'HUNIN_READY\\n'; read gate; test \"$gate\" = HUNIN_STOP",
        16,
    );
    p.await_ready(Duration::from_secs(2)).unwrap();
    let outcome = p
        .cancel(Duration::from_secs(1), Duration::from_secs(1))
        .unwrap();
    assert!(outcome.cancelled);
    assert!(!outcome.cleanup_pending);
    assert!(p.release().is_err());
    assert_eq!(p.phase(), ExecutionPhase::Cancelled);
}

#[test]
fn readiness_requires_actual_ack_and_excessive_lines_fail() {
    let mut p = fixture("printf 'other\\n'; read gate", 16);
    assert!(matches!(
        p.await_ready(Duration::from_secs(1)),
        Err(ExecutionError::Readiness(_))
    ));
    p.cancel(Duration::ZERO, Duration::from_secs(1)).unwrap();
    let mut p = fixture("while :; do printf x; done", 16);
    assert!(matches!(
        p.await_ready(Duration::from_secs(1)),
        Err(ExecutionError::Readiness(_))
    ));
    p.cancel(Duration::ZERO, Duration::from_secs(1)).unwrap();
}

#[test]
fn final_gate_keeps_target_alive_until_observer_finishes_snapshot() {
    let mut p = fixture(
        "printf 'HUNIN_READY\\n'; read gate; test \"$gate\" = HUNIN_GO || exit 17; printf 'HUNIN_WORK_COMPLETE\\n'; read gate; test \"$gate\" = HUNIN_EXIT",
        128,
    );
    p.await_ready(Duration::from_secs(2)).unwrap();
    assert!(!p.wait_for_work(Duration::from_millis(1)).unwrap());
    p.release().unwrap();
    assert!(p.finish().is_err());
    assert!(p.wait_for_work(Duration::from_secs(2)).unwrap());
    assert!(p.work_complete().unwrap());
    assert!(p.child.as_mut().unwrap().poll().unwrap().is_none());
    let frozen = p.acknowledged_elapsed().unwrap();
    std::thread::sleep(Duration::from_millis(120));
    p.finish().unwrap();
    let outcome = p.wait(Duration::from_secs(2)).unwrap();
    assert!(outcome.success);
    assert_eq!(outcome.measured_elapsed, Some(frozen));
    assert_eq!(
        outcome.measurement_end,
        Some(ExecutionBoundary::CompletionAcknowledgment)
    );
    assert!(outcome.elapsed.saturating_sub(frozen) >= Duration::from_millis(100));
}

#[test]
fn prerequisite_diagnostics_survive_readiness_failure_and_stderr_is_bounded() {
    let mut p = fixture("printf 'missing profiler permission' >&2; exit 9", 64);
    assert!(
        p.await_ready(Duration::from_secs(2))
            .unwrap_err()
            .to_string()
            .contains("missing profiler permission")
    );
    let mut p = fixture(
        "printf 'HUNIN_READY\\n'; read gate; printf '123456789' >&2",
        4,
    );
    p.await_ready(Duration::from_secs(2)).unwrap();
    p.release().unwrap();
    let outcome = p.wait(Duration::from_secs(2)).unwrap();
    assert_eq!(outcome.stderr, b"1234");
    assert!(outcome.stderr_truncated);
    assert!(!outcome.cleanup_pending);
}

#[test]
fn late_descriptor_cleanup_is_bounded_and_can_be_confirmed_without_redispatch() {
    let mut p = fixture(
        "printf 'HUNIN_READY\\n'; read gate; (sleep 0.6; printf late; printf warning >&2) & exit 0",
        64,
    );
    assert!(p.confirm_cleanup(Duration::ZERO).is_err());
    p.await_ready(Duration::from_secs(2)).unwrap();
    p.release().unwrap();
    let outcome = p.wait(Duration::from_secs(1)).unwrap();
    assert!(outcome.success);
    assert!(outcome.cleanup_pending);
    let start = Instant::now();
    assert!(!p.confirm_cleanup(Duration::from_millis(10)).unwrap());
    assert!(start.elapsed() < Duration::from_millis(250));
    assert!(
        p.cancel(Duration::ZERO, Duration::ZERO)
            .unwrap()
            .cleanup_pending
    );
    assert!(p.confirm_cleanup(Duration::from_secs(2)).unwrap());
    let finished = p.cancel(Duration::ZERO, Duration::ZERO).unwrap();
    assert!(!finished.cleanup_pending);
    assert_eq!(finished.stdout, b"late");
    assert_eq!(finished.stderr, b"warning");
    assert!(!finished.stdout_truncated && !finished.stderr_truncated);
    assert!(p.confirm_cleanup(Duration::ZERO).unwrap());
}

#[test]
fn nonce_control_keeps_startup_logs_and_ignores_plain_workload_completion() {
    let mut p = PreparedProcess::spawn(&PreparedLaunch {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), "printf 'preload log\\nHUNIN_READY\\npartial preload'; printf 'HUNIN_READY %s\\n' \"$HUNIN_CONTROL_TOKEN\"; read gate; test \"$gate\" = HUNIN_GO || exit 17; printf 'progressHUNIN_WORK_COMPLETE\\nHUNIN_WORK_COMPLETE wrong-token\\npartial work'; sleep 0.16; printf 'HUNIN_WORK_COMPLETE %s\\r\\n' \"$HUNIN_CONTROL_TOKEN\"; read gate; test \"$gate\" = HUNIN_EXIT".into()],
        directory: "/".into(),
        environment: BTreeMap::from([("HUNIN_CONTROL_PROTOCOL".into(), "nonce-lines-v1".into())]),
        stdout_limit: 1024,
    }).unwrap();
    p.await_ready(Duration::from_secs(2)).unwrap();
    p.release().unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    while !p.work_complete().unwrap() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(p.acknowledged_elapsed().unwrap() >= Duration::from_millis(130));
    p.finish().unwrap();
    let outcome = p.wait(Duration::from_secs(2)).unwrap();
    assert!(outcome.success);
    assert_eq!(outcome.stdout,b"preload log\nHUNIN_READY\npartial preloadprogressHUNIN_WORK_COMPLETE\nHUNIN_WORK_COMPLETE wrong-token\npartial work");
}

#[test]
fn nonce_readiness_has_bounded_output_diagnostics_and_a_deadline() {
    let make = |script: &str| {
        PreparedProcess::spawn(&PreparedLaunch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            directory: "/".into(),
            environment: BTreeMap::from([(
                "HUNIN_CONTROL_PROTOCOL".into(),
                "nonce-lines-v1".into(),
            )]),
            stdout_limit: 16,
        })
        .unwrap()
    };
    let mut p = make(
        "printf '%03000d' 0; printf 'HUNIN_READY %s\\r\\n' \"$HUNIN_CONTROL_TOKEN\"; read gate",
    );
    p.await_ready(Duration::from_secs(2)).unwrap();
    p.release().unwrap();
    let outcome = p.wait(Duration::from_secs(2)).unwrap();
    assert_eq!(outcome.stdout, b"0000000000000000");
    assert!(outcome.stdout_truncated);

    let mut p = make("printf 'HUNIN_READY\\nHUNIN_WOR'; exit 9");
    assert!(
        p.await_ready(Duration::from_secs(2))
            .unwrap_err()
            .to_string()
            .contains("startup stdout: HUNIN_READY")
    );
    let outcome = p.cancel(Duration::ZERO, Duration::from_secs(1)).unwrap();
    assert_eq!(outcome.stdout, b"HUNIN_READY\nHUNI");
    assert!(outcome.stdout_truncated);

    let mut p = make("printf 'HUNIN_READY\\n'; read gate");
    assert!(matches!(
        p.await_ready(Duration::from_millis(20)),
        Err(ExecutionError::Deadline(_))
    ));
    p.cancel(Duration::ZERO, Duration::from_secs(1)).unwrap();
}

fn two_stage(script: &str) -> PreparedProcess {
    PreparedProcess::spawn(&PreparedLaunch {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        directory: "/".into(),
        environment: BTreeMap::from([(
            "HUNIN_CONTROL_PROTOCOL".into(),
            "nonce-start-lines".into(),
        )]),
        stdout_limit: 1024,
    })
    .unwrap()
}

#[test]
fn startup_and_readiness_have_independent_deadlines_and_neither_releases_work() {
    let mut early = two_stage(
        r#"echo "HUNIN_READY $HUNIN_CONTROL_TOKEN"; echo "HUNIN_STARTED wrong"; read gate"#,
    );
    assert!(matches!(
        early.await_start(Duration::from_millis(30)),
        Err(ExecutionError::Deadline(
            "runtime startup deadline exceeded"
        ))
    ));
    assert!(early.release().is_err());

    let mut p = two_stage(
        r#"echo "HUNIN_STARTED $HUNIN_CONTROL_TOKEN"; echo "HUNIN_STARTED $HUNIN_CONTROL_TOKEN"; read gate"#,
    );
    p.await_start(Duration::from_secs(2)).unwrap();
    assert!(p.release().is_err());
    assert!(matches!(
        p.await_ready(Duration::from_millis(30)),
        Err(ExecutionError::Deadline(
            "source readiness deadline exceeded"
        ))
    ));
    assert!(p.release().is_err());
}

#[test]
fn direct_readiness_consumes_both_markers_in_order() {
    let mut p = two_stage(
        r#"echo "HUNIN_STARTED $HUNIN_CONTROL_TOKEN"; echo "HUNIN_READY $HUNIN_CONTROL_TOKEN"; read gate; test "$gate" = HUNIN_GO"#,
    );
    p.await_ready(Duration::from_secs(2)).unwrap();
    p.release().unwrap();
    let outcome = p.wait(Duration::from_secs(2)).unwrap();
    assert!(outcome.success);
    assert!(outcome.stdout.is_empty());
}
