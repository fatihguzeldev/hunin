#![cfg(unix)]
use hunin_capture::{ControlQueued, Lifecycle, preview, record_with_deadline};
use serde_json::json;
use std::{
    cell::Cell,
    fs, thread,
    time::{Duration, Instant},
};

#[test]
fn held_helper_cannot_run_after_a_queued_stop_or_a_late_authorization() -> anyhow::Result<()> {
    for stop in [true, false] {
        let dir = tempfile::tempdir()?;
        let startup = r#"printf 1 > held
printf version > "$HUNIN_READY"
while [ ! -s "$HUNIN_GO" ]; do sleep .01; done
printf 1 > work"#;
        let plan = json!({"argv":["/bin/sh","-c",startup],"cwd":dir.path(),"mode":"prepared","sources":["go.cpu"],"preparation_ms":5000});
        let review = preview(&plan)?;
        let reached = Cell::new(false);
        let summary = record_with_deadline(
            &plan,
            &review,
            (!stop).then(|| Instant::now() + Duration::from_millis(500)),
            &mut |_, _| Ok(()),
            &mut || Ok((stop && reached.get()).then(|| "stop".into())),
            &mut |event| {
                if let Lifecycle::Releasing = event {
                    assert!(!reached.replace(true));
                    assert_eq!(fs::read(dir.path().join("held"))?, b"1");
                    if stop {
                        return Err(ControlQueued.into());
                    }
                    thread::sleep(Duration::from_millis(550));
                }
                Ok(())
            },
        )?;
        assert!(reached.get());
        assert_eq!(summary["execution"]["released"], false);
        assert_eq!(summary["execution"]["exited"], true);
        assert_eq!(
            summary["execution"]["stop_reason"],
            if stop { "stop" } else { "preparation timeout" }
        );
        assert!(!dir.path().join("work").exists());
    }
    Ok(())
}

#[test]
fn dispatch_interlocked_with_stop_and_outer_preparation_deadline() -> anyhow::Result<()> {
    for stop in [true, false] {
        let dir = tempfile::tempdir()?;
        let plan = json!({"argv":["/bin/sh","-c","printf 1 > work"],"cwd":dir.path(),"sources":[],"preparation_ms":5000});
        let review = preview(&plan)?;
        let dispatched = Cell::new(false);
        let summary = record_with_deadline(
            &plan,
            &review,
            (!stop).then(|| Instant::now() + Duration::from_millis(300)),
            &mut |_, _| Ok(()),
            &mut || Ok((stop && dispatched.get()).then(|| "stop".into())),
            &mut |event| {
                if let Lifecycle::Dispatch(_) = event {
                    assert!(!dispatched.replace(true));
                    if stop {
                        return Err(ControlQueued.into());
                    }
                    thread::sleep(Duration::from_millis(350));
                }
                Ok(())
            },
        )?;
        assert!(dispatched.get());
        assert_eq!(summary["status"], if stop { "stopped" } else { "failed" });
        assert_eq!(summary["execution"]["started"], false);
        assert_eq!(summary["execution"]["released"], false);
        assert!(!dir.path().join("work").exists());
    }
    Ok(())
}
