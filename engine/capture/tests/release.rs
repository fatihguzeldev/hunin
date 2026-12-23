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

#[test]
fn terminal_write_stall_counts_only_confirmed_lifetime() -> anyhow::Result<()> {
    for exits in [true, false] {
        let dir = tempfile::tempdir()?;
        let command = if exits {
            "while test ! -f finish; do sleep 0.01; done"
        } else {
            "exec sleep 5"
        };
        let plan = json!({"argv":["/bin/sh","-c",command],"cwd":dir.path(),
            "sources":["process"],"interval_ms":20,"duration_ms":2000});
        let review = preview(&plan)?;
        let blocked = Cell::new(false);
        let summary = record_with_deadline(
            &plan,
            &review,
            None,
            &mut |source, _| {
                if source == "process" && !blocked.replace(true) {
                    fs::write(dir.path().join("finish"), [])?;
                    thread::sleep(Duration::from_millis(200));
                }
                Ok(())
            },
            &mut || Ok(blocked.get().then(|| "terminate".into())),
            &mut |_| Ok(()),
        )?;
        let source = &summary["sources"][0];
        let tail = &source["terminal_sampling"];
        assert!(blocked.get());
        if exits {
            assert_eq!(summary["execution"]["stop_reason"], "exit");
            assert_eq!(tail["additional_misses_unknown"], true);
            assert_eq!(source["missed_intervals"], 0);
        } else {
            assert_eq!(summary["execution"]["stop_reason"], "terminate");
            assert!(tail["missed"].as_u64().unwrap() >= 8);
            assert_eq!(source["coverage"], "partial");
            assert_eq!(source["missed_intervals"], tail["missed"]);
        }
    }
    Ok(())
}

#[test]
fn stalled_writer_cannot_start_a_late_snapshot() -> anyhow::Result<()> {
    let plan = json!({"pid":std::process::id(),"sources":["process","threads"],
        "duration_ms":100,"interval_ms":10});
    let mut blocked = false;
    let summary = hunin_capture::record(
        &plan,
        &preview(&plan)?,
        &mut |source, _| {
            assert_eq!(source, "process");
            if !blocked {
                thread::sleep(Duration::from_millis(160));
                blocked = true;
            }
            Ok(())
        },
        &mut || Ok(None),
    )?;
    assert!(blocked);
    assert_eq!(summary["execution"]["stop_reason"], "duration");
    assert_eq!(summary["sources"][1]["observations"], 0);
    assert_eq!(summary["sources"][1]["status"], "failed");
    Ok(())
}

#[test]
fn stalled_group_writer_keeps_the_root_and_marks_the_unread_peer() -> anyhow::Result<()> {
    let mut sleeper = std::process::Command::new("/bin/sleep").arg("5").spawn()?;
    let me = std::process::id();
    let (root, peer) = (me.max(sleeper.id()), me.min(sleeper.id()));
    let plan = json!({"pid":root, "peers":[peer], "sources":["process"],
        "duration_ms":100,"interval_ms":10});
    let mut rows = vec![];
    let result = preview(&plan).and_then(|review| {
        hunin_capture::record(
            &plan,
            &review,
            &mut |_, row| {
                if rows.is_empty() {
                    thread::sleep(Duration::from_millis(160));
                }
                rows.push(row);
                Ok(())
            },
            &mut || Ok(None),
        )
    });
    let alive = sleeper.try_wait()?.is_none();
    if alive {
        sleeper.kill()?;
    }
    sleeper.wait()?;
    assert!(alive);
    let summary = result?;
    assert_eq!(summary["execution"]["stop_reason"], "duration");
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|r| r["pid"] == root && r["process_role"] == "root")
    );
    let membership = &summary["execution"]["process_membership"];
    assert_eq!(membership["incomplete_polls"], 1);
    assert_eq!(membership["unread_members"], 1);
    assert_eq!(membership["lost_members"], 0);
    assert_eq!(summary["sources"][0]["status"], "partial");
    Ok(())
}
