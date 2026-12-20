//! host receipts and route ownership. evidence stays in the project store.
mod receipts;
mod requests;

pub(super) use requests::{Admission, request_digest};

use super::Result;
use hunin_core::project::ProjectBinding;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};

pub(super) struct State {
    db: Connection,
    scope: String,
}
pub fn fingerprint(v: &Value) -> String {
    format!("{:x}", Sha256::digest(v.to_string().as_bytes()))
}
impl State {
    pub fn reader(root: &Path, binding: Option<&ProjectBinding>) -> Result<Option<Self>> {
        Self::open(root, binding, false, Duration::from_secs(2))
    }

    fn open(
        root: &Path,
        b: Option<&ProjectBinding>,
        write: bool,
        timeout: Duration,
    ) -> Result<Option<Self>> {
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
        db.busy_timeout(timeout)?;
        if write {
            db.execute_batch(include_str!("state/schema.sql"))?;
        }
        Ok(Some(Self {
            db,
            scope: fingerprint(&json!(b)),
        }))
    }

    pub fn writer(root: &Path, b: Option<&ProjectBinding>) -> Result<Self> {
        Self::open(root, b, true, Duration::from_secs(2))?.ok_or("missing host store".into())
    }

    pub fn try_writer(root: &Path, b: &ProjectBinding) -> Result<Self> {
        Self::open(root, Some(b), true, Duration::ZERO)?.ok_or("missing host store".into())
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

    pub fn replace_workspace(&self, item: &Value, revision: &str) -> Result<()> {
        let changed = self.db.execute(
            "UPDATE objects SET body=? WHERE scope=? AND kind='workspace'
              AND id=? AND json_extract(body,'$.revision')=?",
            params![
                item.to_string(),
                self.scope,
                super::text(item, "workspace")?,
                revision
            ],
        )?;
        if changed != 1 {
            return Err("conflict: context changed".into());
        }
        Ok(())
    }

    pub fn named(&self, name: &str) -> Result<Option<Value>> {
        let body: Option<String> = self
            .db
            .query_row(
                "SELECT body FROM objects WHERE scope=? AND kind='workspace'
              AND json_extract(body,'$.name')=?",
                params![self.scope, name],
                |r| r.get(0),
            )
            .optional()?;
        Ok(body.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    pub fn custom_names(&self, after: &str) -> Result<Vec<String>> {
        let mut query = self.db.prepare(
            "SELECT json_extract(body,'$.name') AS name FROM objects
             WHERE scope=? AND kind='workspace' AND name>? ORDER BY name LIMIT 65",
        )?;
        Ok(query
            .query_map(params![self.scope, after], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn methods(
        &self,
        definition: &Value,
        case: &str,
        revision: Option<&str>,
    ) -> Result<Vec<Value>> {
        let mut query = self.db.prepare(
            "SELECT body FROM objects WHERE scope=? AND kind='binding'
              AND json_extract(body,'$.definition.id')=? AND json_extract(body,'$.case')=?
              AND (?4 IS NULL OR id=?4) ORDER BY id LIMIT 65",
        )?;
        let rows = query.query_map(
            params![self.scope, super::text(definition, "id")?, case, revision],
            |r| r.get::<_, String>(0),
        )?;
        rows.map(|s| Ok(serde_json::from_str(&s?)?)).collect()
    }

    pub fn group_ids(&self, before: Option<i64>, limit: usize) -> Result<Vec<(i64, String)>> {
        let mut s = self.db.prepare(
            "SELECT rowid,id FROM objects WHERE scope=? AND kind='group' AND rowid < ?
             ORDER BY rowid DESC LIMIT ?",
        )?;
        Ok(s.query_map(
            params![self.scope, before.unwrap_or(i64::MAX), limit],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<rusqlite::Result<_>>()?)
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
        self.db.execute(
            "INSERT INTO objects VALUES(?,?,?,?)
             ON CONFLICT(scope,kind,id) DO UPDATE SET body=excluded.body",
            params![self.scope, kind, id, body.to_string()],
        )?;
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

    /// shared across simultaneous trials, exclusive for removal. a dead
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

    // the retired directory is already gone. only journal cleanup can be retried.
    pub fn finish_purge(&self, key: &str, receipt: Value) -> Value {
        let mut reply = json!({"status":"committed","receipt":receipt});
        if self.purge(key, &reply).is_ok() {
            return reply;
        }
        reply["limits"]["host_cleanup"] = json!("pending");
        self.acknowledge(key, reply)
    }

    fn purge(&self, keep: &str, reply: &Value) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM requests WHERE scope=? AND id<>?",
            params![self.scope, keep],
        )?;
        tx.execute("DELETE FROM objects WHERE scope=?", params![self.scope])?;
        self.record(keep, reply)?;
        tx.commit()?;
        Ok(())
    }
}
