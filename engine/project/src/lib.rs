//! The project is the only writer. A revision, its contents and any receipt
//! become visible together. Opaque revision IDs survive divergent histories.
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

mod authority;
use authority::Authority;
mod evidence;
mod locking;
mod space;
pub use evidence::{MAX_BYTES, event_origin};
pub use space::require_space;
mod work;
pub fn id() -> String {
    Uuid::new_v4().to_string()
}
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn key(s: &str) -> Result<&str> {
    ensure!(
        !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control),
        "invalid identity"
    );
    Ok(s)
}

pub struct Project {
    authority: Option<Authority>,
    db: Connection,
    read_deadline: Option<Instant>,
    pub identity: String,
}
pub struct View<'a> {
    db: &'a Connection,
    pub project: &'a str,
    pub revision: String,
    seq: i64,
}
pub struct Change<'a>(View<'a>, &'a Authority);
impl<'a> std::ops::Deref for Change<'a> {
    type Target = View<'a>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

fn begin<'a>(db: &'a Connection, project: &'a str, authority: &'a Authority) -> Result<Change<'a>> {
    let revision = id();
    db.execute("INSERT INTO revisions(token) VALUES(?)", [&revision])?;
    Ok(Change(
        View {
            seq: db.last_insert_rowid(),
            db,
            project,
            revision,
        },
        authority,
    ))
}

// With a rollback journal, spilling dirty pages holds an exclusive lock
// while a profile is still being decoded. Select buffering before BEGIN
// (changing it inside the transaction is too late for the pager). Limit
// this to bounded deliveries. Large removals can still spill to disk.
fn transaction(db: &mut Connection, delivery: bool) -> Result<rusqlite::Transaction<'_>> {
    db.pragma_update(None, "cache_spill", !delivery)?;
    Ok(db.transaction_with_behavior(TransactionBehavior::Immediate)?)
}

impl Project {
    pub fn init(dir: &Path, quota: Option<i64>) -> Result<Self> {
        ensure!(quota.is_none_or(|v| v >= 0), "negative quota");
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if !dir.exists() {
            builder.recursive(true).create(dir)?;
        }
        ensure!(
            dir.symlink_metadata()?.is_dir(),
            "project directory required"
        );
        let path = dir.canonicalize()?.join("project.sqlite");
        let split_locks = locking::check(dir)?;
        let mut opts = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.write(true)
            .create_new(true)
            .open(&path)
            .context("project already exists or cannot create it")?;
        let mut db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let identity = id();
        let tx = db.transaction()?;
        tx.execute_batch(include_str!("schema.sql"))?;
        tx.execute("INSERT INTO identity VALUES(?,?)", params![identity, quota])?;
        tx.execute("INSERT INTO revisions(token) VALUES(?)", [id()])?;
        tx.commit()?;
        Authority::open(&path, &identity, true, split_locks)?;
        Self::open(dir, true)
    }

    pub fn open(dir: &Path, write: bool) -> Result<Self> {
        Self::connect(dir, write, None)
    }

    /// A single observer's wait includes lock acquisition and all polls.
    /// Never change writer contention policy or replay a caller's closure.
    pub fn observe_until(dir: &Path, deadline: Instant) -> Result<Self> {
        Self::connect(dir, false, Some(deadline))
    }

    fn connect(dir: &Path, write: bool, read_deadline: Option<Instant>) -> Result<Self> {
        let path = dir.canonicalize()?.join("project.sqlite");
        ensure!(
            dir.symlink_metadata()?.is_dir() && path.symlink_metadata()?.is_file(),
            "invalid project path"
        );
        let split_locks = write && locking::check(dir)?;
        let flags = if write {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let db = Connection::open_with_flags(&path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        db.busy_timeout(read_deadline.map_or(Duration::from_secs(5), |d| {
            d.saturating_duration_since(Instant::now())
                .min(Duration::from_secs(60))
        }))?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(version == 3, "unsupported project format {version}");
        let identity: String = db.query_row("SELECT project FROM identity", [], |r| r.get(0))?;
        if write {
            db.execute_batch("PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;")?;
        }
        let authority = write
            .then(|| Authority::open(&path, &identity, false, split_locks))
            .transpose()?;
        Ok(Self {
            db,
            read_deadline,
            identity,
            authority,
        })
    }

    pub fn read<T>(&self, token: Option<&str>, f: impl FnOnce(&View) -> Result<T>) -> Result<T> {
        if let Some(deadline) = self.read_deadline {
            self.db.busy_timeout(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(60)),
            )?;
        }
        let tx = self.db.unchecked_transaction()?;
        let (seq,revision)=tx.query_row("SELECT seq,token FROM revisions WHERE ?1 IS NULL OR token=?1 ORDER BY seq DESC LIMIT 1",[token],|r|Ok((r.get(0)?,r.get(1)?))).context("view unavailable")?;
        f(&View {
            db: &tx,
            project: &self.identity,
            seq,
            revision,
        })
    }

    pub fn change<T>(&mut self, f: impl FnOnce(&Change) -> Result<T>) -> Result<T> {
        self.write(false, f)
    }
    /// Control receipts and terminal outcomes must not be blocked by the data quota.
    pub fn finalize<T>(&mut self, f: impl FnOnce(&Change) -> Result<T>) -> Result<T> {
        self.write(true, f)
    }
    fn write<T>(&mut self, finalizing: bool, f: impl FnOnce(&Change) -> Result<T>) -> Result<T> {
        let authority = self.authority.as_ref().context("read-only project")?;
        let tx = transaction(&mut self.db, !finalizing)?;
        // BEGIN can wait for a writer. Decoding can also run long enough
        // for the bound store to change before publication.
        authority.check(&self.identity)?;
        let c = begin(&tx, &self.identity, authority)?;
        let answer = f(&c)?;
        if !finalizing {
            check_quota(&tx)?;
        }
        authority.check(&self.identity)?;
        tx.commit()?;
        Ok(answer)
    }

    /// Returns false on replay. Never grant dispatch to the holder of an old receipt.
    pub fn submit(
        &mut self,
        op: &str,
        args: &Value,
        f: impl FnOnce(&Change) -> Result<Value>,
    ) -> Result<(Value, bool)> {
        let request = key(args["request"]
            .as_str()
            .context("missing request identity")?)?;
        let fp = digest(&serde_json::to_vec(args)?);
        let authority = self.authority.as_ref().context("read-only project")?;
        let tx = transaction(
            &mut self.db,
            matches!(op, "import" | "restore" | "contribute" | "save"),
        )?;
        authority.check(&self.identity)?;
        if let Some((prior, hash, result)) = tx
            .query_row(
                "SELECT operation,fingerprint,receipt FROM receipts WHERE key=?",
                [request],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Value>(2)?,
                    ))
                },
            )
            .optional()?
        {
            ensure!(
                prior == op && hash == fp,
                "request conflict, submitted intent changed"
            );
            return Ok((result, false));
        }
        let c = begin(&tx, &self.identity, authority)?;
        let mut receipt = f(&c)?;
        ensure!(receipt.is_object(), "invalid mutation receipt");
        receipt["request"] = json!(request);
        receipt["project"] = json!(c.project);
        receipt["revision"] = json!(c.revision);
        tx.execute(
            "INSERT INTO receipts VALUES(?,?,?,?)",
            params![request, op, fp, receipt],
        )?;
        if !matches!(op, "control" | "recover" | "remove") {
            check_quota(&tx)?;
        }
        if matches!(op, "record" | "experiment" | "export" | "browser_contexts") {
            if let Some(dir) = tx.path().and_then(|p| Path::new(p).parent()) {
                // Every new dispatch needs a durable receipt, even for an empty run.
                require_space(dir, 1)?;
            }
            authority.check(&self.identity)?;
            authority.fence(request, &c.revision)?;
        }
        authority.check(&self.identity)?;
        tx.commit()?;
        Ok((receipt, true))
    }
}

impl View<'_> {
    pub fn at(&self, token: &str) -> Result<View<'_>> {
        let seq: i64 = self
            .db
            .query_row(
                "SELECT seq FROM revisions WHERE token=? AND seq<=?",
                params![token, self.seq],
                |r| r.get(0),
            )
            .context("view unavailable")?;
        Ok(View {
            db: self.db,
            project: self.project,
            seq,
            revision: token.into(),
        })
    }

    pub fn revisions_since(&self, from: &str) -> Result<Vec<String>> {
        let start = self.at(from)?.seq;
        let mut stmt = self
            .db
            .prepare("SELECT token FROM revisions WHERE seq>? AND seq<=? ORDER BY seq")?;
        Ok(stmt
            .query_map(params![start, self.seq], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Removal erases the item's versions. Its committed receipt survives.
    pub fn removals_since(&self, from: &str, id: Option<&str>) -> Result<Vec<Value>> {
        let mut stmt = self.db.prepare(
            "SELECT receipt FROM receipts JOIN revisions r ON json_extract(receipt,'$.revision')=r.token
             WHERE operation='remove' AND r.seq>?1 AND r.seq<=?2
             AND (?3 IS NULL OR json_extract(receipt,'$.id')=?3) ORDER BY r.seq",
        )?;
        Ok(stmt
            .query_map(params![self.at(from)?.seq, self.seq, id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn space(&self) -> Result<Value> {
        let (used, quota) = usage(self.db)?;
        Ok(
            json!({"used_bytes":used,"quota_bytes":quota,"remaining_bytes":quota.map(|q|q.saturating_sub(used))}),
        )
    }

    pub fn receipt(&self, key: &str) -> Result<Value> {
        self.db
            .query_row("SELECT receipt FROM receipts WHERE key=? AND json_extract(receipt,'$.revision') IN (SELECT token FROM revisions WHERE seq<=?)", params![key,self.seq], |r| {
                r.get(0)
            })
            .context("request unavailable")
    }

    pub fn get(&self, id: &str) -> Result<Value> {
        self.find(id)?.context("item unavailable")
    }

    pub fn find(&self, id: &str) -> Result<Option<Value>> {
        self.db
            .query_row(
                "SELECT body FROM history WHERE id=? AND rev<=? ORDER BY rev DESC LIMIT 1",
                params![id, self.seq],
                |r| r.get(0),
            )
            .optional()
            .context("cannot read project item")
    }

    pub fn visit_items(&self, mut visit: impl FnMut(Value) -> Result<()>) -> Result<()> {
        let mut q=self.db.prepare("SELECT body FROM history WHERE (id,rev) IN (SELECT id,max(rev) FROM history WHERE rev<=? GROUP BY id) ORDER BY rev DESC,id")?;
        let mut rows = q.query([self.seq])?;
        while let Some(row) = rows.next()? {
            visit(row.get(0)?)?;
        }
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<Value>> {
        let mut items = vec![];
        self.visit_items(|item| {
            items.push(item);
            Ok(())
        })?;
        Ok(items)
    }

    pub fn history(&self, id: &str) -> Result<Vec<Value>> {
        let mut q = self
            .db
            .prepare("SELECT body FROM history WHERE id=? AND rev<=? ORDER BY rev DESC")?;
        Ok(q.query_map(params![id, self.seq], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn dependents(&self, id: &str) -> Result<Vec<String>> {
        let mut q = self.db.prepare(
            "SELECT DISTINCT l.id FROM links l WHERE l.ref=? AND l.rev=(SELECT max(rev) FROM history WHERE id=l.id AND rev<=?) ORDER BY l.id")?;
        Ok(q.query_map(params![id, self.seq], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn impact(&self, id: &str) -> Result<Value> {
        self.removal_impact(id, None)
    }

    pub fn removal_impact(&self, id: &str, artifact: Option<&str>) -> Result<Value> {
        let item = self.get(id)?;
        ensure!(
            item["cleanup"]["status"] != "pending"
                && !matches!(
                    item["status"].as_str(),
                    Some("active" | "accepted" | "pending" | "paused" | "running" | "uncertain")
                ),
            "active or unsettled work"
        );
        if item["kind"] == "experiment" {
            for child in item["positions"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|p| p["recordings"].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
            {
                let pending:Option<bool>=self.db.query_row(
                    "SELECT json_extract(body,'$.cleanup.status') IS 'pending' FROM history WHERE id=? AND rev<=? ORDER BY rev DESC LIMIT 1",
                    params![child,self.seq], |r|r.get(0)).optional()?;
                ensure!(pending != Some(true), "trial cleanup remains pending");
            }
        }
        // Historical links still pin earlier versions. UNION also terminates
        // when two investigations reference each other.
        let mut stmt = self.db.prepare(
            "WITH RECURSIVE dependents(id) AS (
                SELECT ?1 UNION SELECT l.id FROM links l JOIN dependents d ON l.ref=d.id WHERE l.rev<=?2
            ) SELECT id FROM dependents WHERE id<>?1 ORDER BY id")?;
        let affected: Vec<String> = stmt
            .query_map(params![id, self.seq], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut versions = json!({});
        for dependent in &affected {
            let body = self.get(dependent)?;
            ensure!(
                body["cleanup"]["status"] != "pending"
                    && !matches!(
                        body["status"].as_str(),
                        Some(
                            "active" | "accepted" | "pending" | "paused" | "running" | "uncertain"
                        )
                    ),
                "dependent work remains unsettled"
            );
            versions[dependent] = body["version"].clone();
        }
        let mut originals = self.originals(id)?;
        let mut impact = json!({"project":self.project,"id":id,"version":item["version"],"affected":affected,"versions":versions});
        if let Some(artifact) = artifact {
            originals.retain(|m| m["id"] == artifact && m.get("removed_at").is_none());
            ensure!(
                item["kind"] == "recording" && originals.len() == 1,
                "original unavailable"
            );
            impact["artifact"] = json!(artifact);
            impact["retained"] = json!(
                "recording, decoded observations, provenance and saved results remain. export of the original and further decoding from its bytes become unavailable"
            );
        }
        impact["originals"] = json!(originals);
        Ok(impact)
    }
}

fn usage(db: &Connection) -> Result<(i64, Option<i64>)> {
    let (used,quota):(i64,Option<i64>)=db.query_row("SELECT (page_count-freelist_count)*page_size,quota FROM pragma_page_count,pragma_freelist_count,pragma_page_size,identity",[],|r|Ok((r.get(0)?,r.get(1)?)))?;
    Ok((used, quota))
}

fn check_quota(db: &Connection) -> Result<()> {
    let (used, quota) = usage(db)?;
    ensure!(
        quota.is_none_or(|limit| used <= limit),
        "project quota exceeded, publication rolled back"
    );
    Ok(())
}

impl Change<'_> {
    pub fn put(&self, mut body: Value) -> Result<Value> {
        let id = key(body["id"].as_str().context("missing id")?)?.to_owned();
        body["project"] = json!(self.project);
        body["version"] = json!(self.revision);
        self.db.execute(
            "DELETE FROM links WHERE id=? AND rev=?",
            params![id, self.seq],
        )?;
        if let Some(links) = body["links"].as_array() {
            for target in links {
                let other = target.as_str().context("invalid linked identity")?;
                ensure!(other != id, "self link");
                self.get(other)?;
                self.db.execute(
                    "INSERT OR IGNORE INTO links VALUES(?,?,?)",
                    params![id, other, self.seq],
                )?;
            }
        }
        self.db.execute(
            "INSERT INTO history VALUES(?,?,?) ON CONFLICT(id,rev) DO UPDATE SET body=excluded.body",
            params![id, self.seq, body],
        )?;
        Ok(body)
    }

    pub fn remove(&self, id: &str, approved: &Value) -> Result<Value> {
        let artifact = approved
            .get("artifact")
            .map(|v| v.as_str().context("invalid original"))
            .transpose()?;
        let impact = self.removal_impact(id, artifact)?;
        ensure!(&impact == approved, "removal scope changed, review again");
        if let Some(artifact) = artifact {
            // Preserve the projection and its original identity, even when
            // the deleted byte sequence happened to be empty.
            let mut metadata = impact["originals"][0].clone();
            metadata["removed_at"] = json!(self.revision);
            ensure!(
                self.db.execute(
                    "UPDATE originals SET metadata=?,bytes=zeroblob(0) WHERE id=? AND recording=?",
                    params![metadata, artifact, id]
                )? == 1,
                "original unavailable"
            );
            return Ok(
                json!({"id":id,"status":"removed","artifact":artifact,"affected":impact["affected"],"retained":impact["retained"]}),
            );
        }
        for sql in [
            "DELETE FROM originals WHERE recording=?",
            "DELETE FROM observations WHERE recording=?",
            "DELETE FROM deliveries WHERE recording=?",
            "DELETE FROM history WHERE id=?",
            "DELETE FROM links WHERE id=?",
        ] {
            self.db.execute(sql, [id])?;
        }
        Ok(json!({"id":id,"status":"removed","affected":impact["affected"]}))
    }

    pub fn set_quota(&self, quota: Option<i64>) -> Result<Value> {
        self.db.execute("UPDATE identity SET quota=?", [quota])?;
        self.space()
    }
}
