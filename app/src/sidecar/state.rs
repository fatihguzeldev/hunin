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
    pub fn receipt(&self, id: &str) -> Result<Option<Value>> {
        let row: Option<(String, Option<String>)> = self
            .db
            .query_row(
                "SELECT kind,answer FROM requests WHERE scope=? AND id=?",
                params![self.scope, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(kind, s)| match s {
            Some(s) => Ok(serde_json::from_str(&s)?),
            None => Ok(json!({"status":"uncertain","receipt":{"request_id":id,"kind":kind}})),
        })
        .transpose()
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
            return self.receipt(id);
        }
        tx.execute(
            "INSERT INTO requests(scope,id,kind,digest) VALUES(?,?,?,?)",
            params![self.scope, id, kind, digest],
        )?;
        if kind == "hunin_measure" && a["intent"]["kind"] == "ordered" {
            for trial in a["intent"]["trials"].as_array().ok_or("missing trials")? {
                tx.execute(
                    "INSERT INTO requests(scope,id,kind,digest,group_id) VALUES(?,?,?,?,?)",
                    params![
                        self.scope,
                        super::text(trial, "request_id")?,
                        kind,
                        fingerprint(trial),
                        id
                    ],
                )?;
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn group_reservations_are_atomic_and_block_independent_dispatch() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = State::writer(tmp.path(), None).unwrap();
        let mut a = json!({"request_id":"group","intent":{"kind":"ordered","trials":[{"request_id":"x"},{"request_id":"x"}]}});
        assert!(s.reserve("hunin_measure", &a).is_err());
        assert!(s.receipt("x").unwrap().is_none());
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

impl State {
    // Admission and a concurrent stop have one order across stdio clients.
    pub fn admit(&self, group: &str, id: &str) -> Result<bool> {
        let body = json!({"status":"pending","phase":"starting","receipt":{"request_id":id,"coordination":group}});
        Ok(self.db.execute("UPDATE requests SET answer=? WHERE scope=? AND id=? AND group_id=? AND json_extract(answer,'$.phase')='unstarted' AND NOT EXISTS (SELECT 1 FROM objects WHERE scope=? AND kind='stop' AND id=?)",
          params![body.to_string(),self.scope,id,group,self.scope,group])?==1)
    }
}
