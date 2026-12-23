#![cfg(unix)]
use hunin_capture::{ControlQueued, Lifecycle, preview, record_with_lifecycle};
use serde_json::json;
use std::{cell::Cell, fs, thread, time::Duration};

#[test]
fn held_helper_cannot_run_after_a_queued_stop_or_a_late_authorization() -> anyhow::Result<()> {
    for stop in [true, false] {
        let dir = tempfile::tempdir()?;
        let startup = r#"printf 1 > held
printf version > "$HUNIN_READY"
while [ ! -s "$HUNIN_GO" ]; do sleep .01; done
printf 1 > work"#;
        let plan = json!({"argv":["/bin/sh","-c",startup],"cwd":dir.path(),"mode":"prepared","sources":["go.cpu"],"preparation_ms":if stop {5000} else {500}});
        let review = preview(&plan)?;
        let reached = Cell::new(false);
        let summary = record_with_lifecycle(
            &plan,
            &review,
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
