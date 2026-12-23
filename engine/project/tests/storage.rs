use anyhow::Result;
use hunin_project::Project;
use serde_json::json;
use std::{fs, thread};

#[test]
fn two_clients_one_dispatch_and_no_replay_after_closure() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut project = Project::init(root.path(), None)?;
    let submit = || -> Result<_> {
        let mut db = Project::open(root.path(), true)?;
        db.submit("launch", &json!({"request":"k","target":"a"}), |tx| {
            tx.reserve("r", "private")?;
            tx.put(json!({"id":"r","kind":"recording","status":"active"}))?;
            Ok(json!({"id":"r"}))
        })
    };
    let (a, b) = thread::scope(|scope| {
        let a = scope.spawn(submit);
        let b = scope.spawn(submit);
        (a.join().unwrap().unwrap(), b.join().unwrap().unwrap())
    });
    assert_eq!(a.0, b.0);
    assert_ne!(a.1, b.1);
    assert!(
        project
            .submit(
                "launch",
                &json!({"request":"k","target":"b"}),
                |_| unreachable!()
            )
            .is_err()
    );
    assert!(project.change(|tx| tx.claim("r", "other")).is_err());
    project.change(|tx| tx.claim("r", "private"))?;
    assert!(project.change(|tx| tx.claim("r", "private")).is_err());
    project.change(|tx| tx.release("r"))?;
    assert!(!submit()?.1);
    Ok(())
}

#[test]
fn delivery_integrity_and_interruption() -> Result<()> {
    let root = tempfile::tempdir()?;
    assert!(Project::open(root.path(), false).is_err());
    assert!(fs::read_dir(root.path())?.next().is_none());
    let mut db = Project::init(root.path(), None)?;
    db.change(|tx| tx.put(json!({"id":"r","status":"active","kind":"recording"})))?;
    let row = json!({"value":18446744073709551615u64,"event_id":"e"});
    let a = db.change(|tx| tx.publish("r", "s", "g", "1", std::slice::from_ref(&row), None))?;
    assert!(
        db.change(|tx| tx.publish("r", "s", "g", "2", &[row.clone(), json!(false)], None))
            .is_err()
    );
    assert!(
        db.change(|tx| tx.publish("r", "s", "g", "1", &[], None))
            .is_err()
    );
    db.change(|tx| tx.put(json!({"id":"r","status":"complete","kind":"recording"})))?;
    assert_eq!(
        a,
        db.change(|tx| tx.publish("r", "s", "g", "1", &[row], None))?
    );
    assert!(
        db.change(|tx| tx.publish("r", "s", "g", "2", &[], None))
            .is_err()
    );
    db.read(None, |v| {
        let rows = v.rows("r", Some("s"))?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["value"].as_u64(), Some(u64::MAX));
        Ok(())
    })
}

#[test]
fn divergent_views_and_removal_recheck() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut db = Project::init(root.path(), None)?;
    let file = root.path().join("project.sqlite");
    let backup = fs::read(&file)?;
    let original = db.change(|c| c.put(json!({"id":"S","value":3})))?;
    drop(db);
    fs::write(file, backup)?;
    let mut db = Project::open(root.path(), true)?;
    db.change(|c| c.put(json!({"id":"S","value":30})))?;
    assert!(
        db.read(original["version"].as_str(), |v| v.get("S"))
            .is_err()
    );
    let impact = db.read(None, |v| v.impact("S"))?;
    db.change(|c| c.put(json!({"id":"selection","links":["S"]})))?;
    assert!(db.change(|c| c.remove("S", &impact)).is_err());
    let impact = db.read(None, |v| v.impact("S"))?;
    db.change(|c| c.put(json!({"id":"independent"})))?;
    db.change(|c| c.remove("S", &impact))?;
    assert!(db.read(None, |v| v.get("S")).is_err());
    Ok(())
}

#[test]
fn control_and_cleanup_survive_quota() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut db = Project::init(root.path(), Some(1))?;
    assert!(db.change(|tx| tx.put(json!({"id":"oversize"}))).is_err());
    db.submit("control", &json!({"request":"stop"}), |_| {
        Ok(json!({"status":"stopped"}))
    })?;
    db.finalize(|tx| tx.put(json!({"id":"ended","status":"partial"})))?;
    assert!(db.read(None, |v| v.get("oversize")).is_err());
    Ok(())
}

#[test]
fn history_and_indirect_users_are_part_of_removal_approval() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut db = Project::init(root.path(), None)?;
    let a = db.change(|c| c.put(json!({"id":"a"})))?;
    let b = db.change(|c| c.put(json!({"id":"b","links":["a"]})))?;
    let d = db.change(|c| c.put(json!({"id":"d","links":["b"]})))?;
    let impact = db.read(None, |v| {
        let before = v.at(b["version"].as_str().unwrap())?;
        assert!(
            before
                .revisions_since(d["version"].as_str().unwrap())
                .is_err()
        );
        assert_eq!(
            v.revisions_since(a["version"].as_str().unwrap())?,
            [
                b["version"].as_str().unwrap(),
                d["version"].as_str().unwrap()
            ]
        );
        v.impact("a")
    })?;
    assert_eq!(impact["affected"], json!(["b", "d"]));
    db.change(|c| c.put(json!({"id":"d","links":[]})))?;
    assert!(db.change(|c| c.remove("a", &impact)).is_err());
    assert_eq!(
        db.read(None, |v| v.impact("a"))?["affected"],
        json!(["b", "d"])
    );
    Ok(())
}

#[test]
fn copied_store_and_rolled_back_receipts_cannot_authorize_a_second_launch() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("project.sqlite");
    let mut db = Project::init(root.path(), None)?;
    let old = fs::read(&path)?;
    let args = json!({"request":"dispatch"});
    db.submit("record", &args, |_| Ok(json!({"id":"original"})))?;
    db.change(|c| {
        c.reserve("worker", "secret")?;
        c.claim("worker", "secret")
    })?;
    let metrics = json!({"temporary":true,"available_rows":9});
    db.update_monitor("worker", "secret", &metrics)?;
    assert_eq!(
        Project::open(root.path(), false)?.monitor("worker")?,
        Some(metrics)
    );
    drop(db);
    let duplicate = tempfile::tempdir()?;
    for name in ["project.sqlite", "dispatch.sqlite"] {
        fs::copy(root.path().join(name), duplicate.path().join(name))?;
    }
    let snapshot = Project::open(duplicate.path(), false)?;
    assert!(snapshot.monitor("worker").is_err());
    assert!(Project::open(duplicate.path(), true).is_err());
    fs::write(&path, old)?;
    let mut db = Project::open(root.path(), true)?;
    assert!(
        db.submit("record", &args, |c| c.put(json!({"id":"second"})))
            .is_err()
    );
    assert!(db.read(None, |v| v.get("second")).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn detached_dispatch_journal_invalidates_a_live_writer() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut db = Project::init(root.path(), None)?;
    db.change(|tx| {
        tx.reserve("owner", "secret")?;
        tx.claim("owner", "secret")
    })?;
    db.update_monitor("owner", "secret", &json!({"rows":1}))?;
    let live = root.path().join("dispatch.sqlite");
    let old = root.path().join("inactive");
    fs::rename(&live, &old)?;
    fs::copy(&old, &live)?;
    assert!(Project::open(root.path(), true).is_err());
    let reader = Project::open(root.path(), false)?;
    assert!(reader.monitor("owner").is_err());
    assert!(reader.read(None, |v| v.worker_claimed("owner"))?);
    assert!(
        db.update_monitor("owner", "secret", &json!({"rows":2}))
            .is_err()
    );
    assert!(db.finalize(|c| c.release("owner")).is_err());
    fs::rename(&old, &live)?;
    assert_eq!(db.monitor("owner")?, Some(json!({"rows":1})));
    db.finalize(|c| c.release("owner"))
}

#[test]
fn lost_authority_rolls_back_publication_and_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut db = Project::init(root.path(), None)?;
    let prior = db.change(|c| c.put(json!({"id":"evidence","value":1})))?;
    let guard = rusqlite::Connection::open(root.path().join("dispatch.sqlite"))?;
    let binding: String = guard.query_row("SELECT binding FROM origin", [], |r| r.get(0))?;
    let replace = || -> Result<()> {
        guard.execute("UPDATE origin SET binding='changed'", [])?;
        Ok(())
    };
    let result = db.change(|c| {
        c.put(json!({"id":"evidence","value":2}))?;
        replace()
    });
    assert!(result.is_err());
    assert_eq!(db.read(None, |v| v.get("evidence"))?, prior);
    guard.execute("UPDATE origin SET binding=?", [&binding])?;
    let args = json!({"request":"dispatch"});
    assert!(
        db.submit("record", &args, |c| {
            let item = c.put(json!({"id":"attempt"}))?;
            replace()?;
            Ok(item)
        })
        .is_err()
    );
    assert!(db.read(None, |v| v.get("attempt")).is_err());
    guard.execute("UPDATE origin SET binding=?", [&binding])?;
    assert!(
        db.submit("record", &args, |c| c.put(json!({"id":"first"})))?
            .1
    );
    Ok(())
}

#[test]
fn quota_exhaustion_preserves_last_monitor_snapshot() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut db = Project::init(root.path(), Some(512 * 1024))?;
    db.change(|c| {
        c.reserve("w", "secret")?;
        c.claim("w", "secret")
    })?;
    db.update_monitor("w", "secret", &json!({"rows":1}))?;
    assert!(
        db.update_monitor("w", "secret", &json!({"value":"x".repeat(600*1024)}))
            .is_err()
    );
    assert_eq!(db.monitor("w")?, Some(json!({"rows":1})));
    db.finalize(|c| c.release("w"))?;
    assert_eq!(db.monitor("w")?, None);
    Ok(())
}

#[test]
fn reader_sees_prior_revision_while_large_original_is_staged() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut writer = Project::init(root.path(), None)?;
    let initial =
        writer.change(|c| c.put(json!({"id":"session","kind":"recording","status":"active"})))?;
    let committed = writer.change(|c| {
        c.retain("session", "profile", "xml", &vec![23u8; 8 << 20])?;
        let item = c.put(json!({"id":"session","kind":"recording","status":"complete"}))?;
        let reader = Project::open(root.path(), false)?;
        assert_eq!(reader.read(None, |v| v.get("session"))?, initial);
        Ok(item)
    })?;
    assert_eq!(
        Project::open(root.path(), false)?.read(None, |v| v.get("session"))?,
        committed
    );
    Ok(())
}

#[test]
fn interrupted_trial_reservation_cannot_be_reissued_for_the_same_owner() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut db = Project::init(root.path(), None)?;
    db.change(|c| {
        c.reserve("first", "secret")?;
        c.claim("first", "secret")?;
        c.reserve("second", "private")?;
        c.claim("second", "private")
    })?;
    assert!(
        db.change(|c| c.reserve_position("first", "invalid", 0))
            .is_err()
    );
    let failed: Result<()> = db.change(|c| {
        c.check_position("first", 0)?;
        c.reserve_position("first", "secret", 0)?;
        anyhow::bail!("interrupted before project commit")
    });
    assert!(failed.unwrap_err().to_string().contains("interrupted"));
    drop(db);
    let mut db = Project::open(root.path(), true)?;
    assert!(db.change(|c| c.check_position("first", 0)).is_err());
    assert!(
        db.change(|c| c.reserve_position("first", "secret", 0))
            .is_err()
    );
    db.change(|c| c.reserve_position("second", "private", 0))?;
    Ok(())
}
