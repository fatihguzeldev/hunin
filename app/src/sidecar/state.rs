//! Host receipts and route ownership. Evidence stays in the project store.
use super::Result;
use hunin_core::project::ProjectBinding;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

pub(super) struct State {
    db: Connection,
    scope: String,
}
pub fn fingerprint(v: &Value) -> String {
    format!("{:x}", Sha256::digest(v.to_string().as_bytes()))
}
impl State {
    pub fn open(root: &Path, b: Option<&ProjectBinding>, write: bool) -> Result<Option<Self>> {
        let path = root.join("sidecar.sqlite");
        if !write && !path.try_exists()? {
            return Ok(None);
        }
        if path.is_symlink() {
            return Err("unexpected host store link".into());
        }
        let db = if write {
            Connection::open(path)?
        } else {
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?
        };
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        if write {
            db.execute_batch("CREATE TABLE IF NOT EXISTS requests(scope TEXT,id TEXT,kind TEXT,digest TEXT,group_id TEXT,answer TEXT, PRIMARY KEY(scope,id)) STRICT;
                CREATE TABLE IF NOT EXISTS objects(scope TEXT,kind TEXT,id TEXT,body TEXT NOT NULL,PRIMARY KEY(scope,kind,id)) STRICT;")?;
        }
        Ok(Some(Self {
            db,
            scope: fingerprint(&json!(b)),
        }))
    }
    pub fn writer(root: &Path, b: Option<&ProjectBinding>) -> Result<Self> {
        Self::open(root, b, true)?.ok_or("missing host store".into())
    }
    pub fn get(&self, kind: &str, id: &str) -> Result<Option<Value>> {
        let raw: Option<String> = self
            .db
            .query_row(
                "SELECT body FROM objects WHERE scope=? AND kind=? AND id=?",
                params![self.scope, kind, id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
    }
    // Look up the approved immutable entry, independent of the view at
    // which a later client rediscovered it or the size of the host catalog.
    pub fn method(&self, definition: &Value, case: &str) -> Result<Option<Value>> {
        let body:Option<String>=self.db.query_row(
            "SELECT body FROM objects WHERE scope=? AND kind='binding' AND json_extract(body,'$.definition.id')=? AND json_extract(body,'$.case')=? ORDER BY rowid DESC LIMIT 1",
            params![self.scope,super::text(definition,"id")?,case],|r|r.get(0)).optional()?;
        Ok(body.map(|s| serde_json::from_str(&s)).transpose()?)
    }
    pub fn list(&self, kind: &str) -> Result<Vec<Value>> {
        let mut s = self.db.prepare(
            "SELECT body FROM objects WHERE scope=? AND kind=? ORDER BY rowid DESC LIMIT 64",
        )?;
        s.query_map(params![self.scope, kind], |r| r.get::<_, String>(0))?
            .map(|s| Ok(serde_json::from_str(&s?)?))
            .collect()
    }
    pub fn peer(&self) -> Result<Self> {
        let path = self.db.path().ok_or("host journal must be durable")?;
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        Ok(Self {
            db,
            scope: self.scope.clone(),
        })
    }
    pub fn try_put(&self, kind: &str, id: &str, body: &Value) -> Result<bool> {
        Ok(self.db.execute(
            "INSERT OR IGNORE INTO objects VALUES(?,?,?,?)",
            params![self.scope, kind, id, body.to_string()],
        )? == 1)
    }
    pub fn put(&self, kind: &str, id: &str, body: &Value) -> Result<()> {
        self.db.execute("INSERT INTO objects VALUES(?,?,?,?) ON CONFLICT(scope,kind,id) DO UPDATE SET body=excluded.body",params![self.scope,kind,id,body.to_string()])?;
        Ok(())
    }
    pub fn remove(&self, kind: &str, id: &str) -> Result<()> {
        if self.db.execute(
            "DELETE FROM objects WHERE scope=? AND kind=? AND id=?",
            params![self.scope, kind, id],
        )? != 1
        {
            return Err("unknown host object".into());
        }
        Ok(())
    }
    fn lock_path(&self, kind: &str, id: &str) -> Result<std::path::PathBuf> {
        let path = self.db.path().ok_or("missing journal path")?;
        Ok(Path::new(path)
            .with_file_name(format!(".{kind}-{}", fingerprint(&json!([self.scope, id])))))
    }
    pub fn owner_path(&self, id: &str) -> Result<std::path::PathBuf> {
        self.lock_path("owner", id)
    }
    /// Shared across simultaneous trials, exclusive for removal. A dead
    /// process cannot strand a producer in a permanently busy state.
    pub fn binding_lease(&self, id: &str, exclusive: bool) -> Result<std::fs::File> {
        let path = self.lock_path("binding", id)?;
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        }
        .map_err(|_| "busy")?;
        Ok(file)
    }
    pub fn receipt(&self, id: &str) -> Result<Option<Value>> {
        let row: Option<(String, Option<String>, Option<String>)> = self
            .db
            .query_row(
                "SELECT kind,answer,group_id FROM requests WHERE scope=? AND id=?",
                params![self.scope, id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((kind, answer, group)) = row else {
            return Ok(None);
        };
        let Some(body) = answer else {
            return Ok(Some(
                json!({"status":"uncertain","receipt":{"request_id":id,"kind":kind}}),
            ));
        };
        let mut v: Value = serde_json::from_str(&body)?;
        if kind == "hunin_measure"
            && matches!(v["status"].as_str(), Some("accepted" | "pending"))
            && !matches!(v["phase"].as_str(), Some("stopped" | "unstarted"))
        {
            let owner = group.as_deref().unwrap_or(id);
            // The stdio client and its worker can both disappear before the
            // first lease. Confirm the token is still unconsumed after inspection.
            if v["phase"] == "queued"
                && let Some(dispatch) = self.get("dispatch", owner)?
            {
                let worker = serde_json::from_value::<hunin_platforms::ProcessInstance>(
                    dispatch["worker"].clone(),
                )
                .ok();
                let gone = worker.and_then(|expected| {
                    match hunin_platforms::process::inspect_identity(expected.pid) {
                        Ok(found) => Some(!expected.same_instance(&found)),
                        Err(e) if e.kind == hunin_platforms::process::ErrorKind::ProcessGone => {
                            Some(true)
                        }
                        Err(_) => None,
                    }
                });
                if gone != Some(false) && self.get("dispatch", owner)?.as_ref() == Some(&dispatch) {
                    if gone == Some(true) {
                        v["status"] = json!("terminal");
                        v["phase"] = json!("cancelled");
                    } else {
                        v["status"] = json!("uncertain");
                        v["phase"] = json!("owner_unconfirmed");
                    }
                }
                return Ok(Some(v));
            }
            // A visible file alone proves nothing. The owner consumes dispatch
            // only after locking it. A terminal answer can also race this read.
            if let Ok(file) = std::fs::File::open(self.owner_path(owner)?)
                && file.try_lock_shared().is_ok()
                && self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM requests WHERE scope=?1 AND id=?2 AND answer=?3)
                     AND NOT EXISTS(SELECT 1 FROM objects WHERE scope=?1 AND kind='dispatch' AND id=?4)",
                    params![self.scope, id, body, owner],
                    |row| row.get::<_, bool>(0),
                )?
            {
                v["status"] = json!("uncertain");
                v["phase"] = json!("owner_lost");
                v.as_object_mut().unwrap().remove("control");
                v.as_object_mut().unwrap().remove("data");
                if let Some(run) = v["receipt"].get("run").cloned() {
                    v["control"] = json!([{"name":"hunin_control","arguments":{"launch":id,"run":run,"action":"recover"}}]);
                }
            }
        }
        Ok(Some(v))
    }
    /// Reserve all keys before dispatch. Never execute a child through the
    /// public single-trial path, even while its coordinator is stopped.
    pub fn reserve(&mut self, kind: &str, a: &Value) -> Result<Option<Value>> {
        let mut frozen = a.clone();
        frozen.as_object_mut().ok_or("object")?.remove("wait_ms");
        let id = super::text(a, "request_id")?;
        let digest = fingerprint(&json!([kind, frozen]));
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let prior: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT digest,group_id FROM requests WHERE scope=? AND id=?",
                params![self.scope, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((old, group)) = prior {
            if old != digest || group.is_some() {
                return Err("conflict: request key already reserved".into());
            }
            drop(tx);
            return self
                .receipt(id)?
                .map(Some)
                .ok_or_else(|| "conflict: request reservation changed".into());
        }
        tx.execute(
            "INSERT INTO requests(scope,id,kind,digest) VALUES(?,?,?,?)",
            params![self.scope, id, kind, digest],
        )?;
        if kind == "hunin_measure" && a["intent"]["kind"] == "ordered" {
            tx.execute(
                "INSERT INTO objects VALUES(?,?,?,?)",
                params![self.scope, "group", id, a.to_string()],
            )?;
            for trial in a["intent"]["trials"].as_array().ok_or("missing trials")? {
                let key = super::text(trial, "request_id")?;
                let pending = json!({"status":"pending","phase":"unstarted","receipt":{"request_id":key,"coordination":id}});
                let inserted = tx.execute(
                    "INSERT INTO requests(scope,id,kind,digest,group_id,answer)
                     VALUES(?,?,?,?,?,?) ON CONFLICT(scope,id) DO NOTHING",
                    params![
                        self.scope,
                        key,
                        kind,
                        fingerprint(trial),
                        id,
                        pending.to_string()
                    ],
                )?;
                if inserted == 0 {
                    return Err("conflict: trial key already reserved".into());
                }
            }
        }
        tx.commit()?;
        Ok(None)
    }
    pub fn record(&self, id: &str, v: &Value) -> Result<()> {
        if self.db.execute(
            "UPDATE requests SET answer=? WHERE scope=? AND id=?",
            params![v.to_string(), self.scope, id],
        )? != 1
        {
            return Err("missing request reservation".into());
        }
        Ok(())
    }
    pub fn purge(&mut self, keep: &str) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "DELETE FROM requests WHERE scope=? AND id<>?",
            params![self.scope, keep],
        )?;
        tx.execute("DELETE FROM objects WHERE scope=?", params![self.scope])?;
        tx.commit()?;
        Ok(())
    }
}

impl State {
    // Admission and a concurrent stop have one order across stdio clients.
    pub fn admit(&self, group: &str, id: &str) -> Result<bool> {
        let body = json!({"status":"pending","phase":"starting","receipt":{"request_id":id,"coordination":group}});
        Ok(self.db.execute("UPDATE requests SET answer=? WHERE scope=? AND id=? AND group_id=? AND json_extract(answer,'$.phase')='unstarted' AND NOT EXISTS (SELECT 1 FROM objects WHERE scope=? AND kind='stop' AND id=?)",
          params![body.to_string(),self.scope,id,group,self.scope,group])?==1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queued_dispatch_is_not_a_lost_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = State::writer(tmp.path(), None).unwrap();
        let reader = s.peer().unwrap();
        s.reserve("hunin_measure", &json!({"request_id":"x"}))
            .unwrap();
        s.record("x", &json!({"status":"accepted","phase":"queued"}))
            .unwrap();
        let worker = hunin_platforms::process::inspect_identity(std::process::id()).unwrap();
        s.put("dispatch", "x", &json!({"token":"token","worker":worker}))
            .unwrap();
        let file = std::fs::File::create(s.owner_path("x").unwrap()).unwrap();
        assert_eq!(reader.receipt("x").unwrap().unwrap()["phase"], "queued");
        file.try_lock().unwrap();
        s.remove("dispatch", "x").unwrap();
        assert_eq!(reader.receipt("x").unwrap().unwrap()["phase"], "queued");
        drop(file);
        assert_eq!(reader.receipt("x").unwrap().unwrap()["phase"], "owner_lost");
        s.record("x", &json!({"status":"terminal","phase":"succeeded"}))
            .unwrap();
        assert_eq!(reader.receipt("x").unwrap().unwrap()["phase"], "succeeded");
    }

    #[test]
    fn a_queued_worker_must_still_be_the_original_process() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = State::writer(tmp.path(), None).unwrap();
        let request = json!({"request_id":"x"});
        s.reserve("hunin_measure", &request).unwrap();
        s.record("x", &json!({"status":"accepted","phase":"queued"}))
            .unwrap();
        s.put("dispatch", "x", &json!({"token":"token"})).unwrap();
        assert_eq!(s.receipt("x").unwrap().unwrap()["status"], "uncertain");
        let mut worker = hunin_platforms::process::inspect_identity(std::process::id()).unwrap();
        worker.start_identity.push_str("-earlier");
        s.put("dispatch", "x", &json!({"token":"token","worker":worker}))
            .unwrap();
        let status = s.receipt("x").unwrap().unwrap();
        assert_eq!(status["phase"], "cancelled");
        assert_eq!(
            s.reserve("hunin_measure", &request).unwrap().unwrap(),
            status
        );
    }

    #[test]
    fn group_reservations_are_atomic_and_block_independent_dispatch() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = State::writer(tmp.path(), None).unwrap();
        let mut a = json!({"request_id":"group","intent":{"kind":"ordered","trials":[{"request_id":"x"},{"request_id":"x"}]}});
        s.reserve("hunin_measure", &json!({"request_id":"old"}))
            .unwrap();
        s.record("old", &json!({"status":"terminal"})).unwrap();
        for collision in ["x", "group", "old"] {
            a["intent"]["trials"][1]["request_id"] = json!(collision);
            let conflict = s.reserve("hunin_measure", &a).unwrap_err();
            assert_eq!(crate::sidecar::error(conflict)["error"]["code"], "conflict");
            assert!(s.receipt("x").unwrap().is_none());
            assert!(s.receipt("group").unwrap().is_none());
            assert!(s.get("group", "group").unwrap().is_none());
            assert_eq!(s.receipt("old").unwrap().unwrap()["status"], "terminal");
        }
        a["intent"]["trials"][1]["request_id"] = json!("y");
        assert!(s.reserve("hunin_measure", &a).unwrap().is_none());
        assert!(
            s.reserve("hunin_measure", &json!({"request_id":"y"}))
                .is_err()
        );
        s.record("group", &json!({"status":"pending"})).unwrap();
        a["wait_ms"] = json!(500);
        assert_eq!(
            s.reserve("hunin_measure", &a).unwrap().unwrap()["status"],
            "pending"
        );
    }
}
