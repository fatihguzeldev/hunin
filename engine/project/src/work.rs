use super::*;

impl Change<'_> {
    pub fn check_worker_lock(&self, worker: &Value) -> Result<()> {
        ensure!(
            !self.1.split_locks || worker["lock_reopened"] == true,
            "cannot verify an older worker lock on this filesystem"
        );
        Ok(())
    }

    /// The project write transaction serializes admission. This independent
    /// commit survives restoring an older project at the same file identity.
    pub fn reserve_position(&self, owner: &str, secret: &str, position: usize) -> Result<()> {
        self.authorized(owner, secret)?;
        self.1.check(self.project)?;
        self.1.fence_position(owner, position, &self.revision)
    }
    pub fn check_position(&self, owner: &str, position: usize) -> Result<()> {
        self.1.check(self.project)?;
        self.1.check_position(owner, position)
    }

    // The authority travels only in the private worker pipe. A copied project
    // or public receipt has no secret with which to start a pending worker.
    pub fn reserve(&self, owner: &str, secret: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO owners(id,authority) VALUES(?,?)",
            params![owner, digest(secret.as_bytes())],
        )?;
        Ok(())
    }
    pub fn claim(&self, owner: &str, secret: &str) -> Result<()> {
        ensure!(
            self.db.execute(
                "UPDATE owners SET started=1 WHERE id=? AND authority=? AND started=0",
                params![owner, digest(secret.as_bytes())]
            )? == 1,
            "worker already claimed or unavailable"
        );
        Ok(())
    }
    pub fn release(&self, owner: &str) -> Result<()> {
        self.db.execute("DELETE FROM owners WHERE id=?", [owner])?;
        self.db.execute("DELETE FROM monitor WHERE id=?", [owner])?;
        let mut stmt = self.db.prepare("SELECT body FROM controls WHERE owner=?")?;
        for cmd in stmt.query_map([owner], |r| r.get::<_, Value>(0))? {
            let mut cmd = cmd?;
            cmd["status"] = json!("unconfirmed");
            cmd["outcome"] = json!({"status":"unconfirmed","action":cmd["action"],"reason":"owner closed before confirming delivery"});
            self.put(cmd)?;
        }
        self.db
            .execute("DELETE FROM controls WHERE owner=?", [owner])?;
        Ok(())
    }
    pub fn enqueue(&self, owner: &str, command: Value) -> Result<()> {
        let count = self.db.execute(
            "INSERT INTO controls(owner,body) SELECT id,? FROM owners WHERE id=?",
            params![command, owner],
        )?;
        ensure!(count == 1, "no live control owner");
        self.put(command)?;
        Ok(())
    }
    pub fn settle(&self, owner: &str, mut command: Value, outcome: Value) -> Result<()> {
        ensure!(
            self.db.execute(
                "DELETE FROM controls WHERE owner=? AND body=?",
                params![owner, command]
            )? == 1,
            "stale control"
        );
        command["status"] = outcome["status"].clone();
        command["outcome"] = outcome;
        self.put(command)?;
        Ok(())
    }
}
impl View<'_> {
    pub fn worker_claimed(&self, owner: &str) -> Result<bool> {
        self.db
            .query_row("SELECT started FROM owners WHERE id=?", [owner], |r| {
                r.get(0)
            })
            .context("missing worker authority")
    }
    pub fn authorized(&self, owner: &str, secret: &str) -> Result<()> {
        let valid: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM owners WHERE id=? AND authority=? AND started=1)",
            params![owner, digest(secret.as_bytes())],
            |r| r.get(0),
        )?;
        ensure!(valid, "stale owner");
        Ok(())
    }
    pub fn control(&self, owner: &str) -> Result<Option<Value>> {
        Ok(self
            .db
            .query_row(
                "SELECT body FROM controls WHERE owner=? ORDER BY seq LIMIT 1",
                [owner],
                |r| r.get(0),
            )
            .optional()?)
    }
}
impl Project {
    pub fn monitor(&self, owner: &str) -> Result<Option<Value>> {
        // A copied heartbeat belongs to the original worker and host clock.
        let path = Path::new(self.db.path().context("project path unavailable")?);
        Authority::verify_live_reader(path, &self.identity)?;
        Ok(self
            .db
            .query_row("SELECT metrics FROM monitor WHERE id=?", [owner], |r| {
                r.get(0)
            })
            .optional()?)
    }
    pub fn update_monitor(&self, owner: &str, secret: &str, metrics: &Value) -> Result<()> {
        let authority = self.authority.as_ref().context("read-only project")?;
        let tx = rusqlite::Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        authority.check(&self.identity)?;
        ensure!(tx.execute("INSERT OR REPLACE INTO monitor SELECT id,? FROM owners WHERE id=? AND authority=? AND started=1",params![metrics,owner,digest(secret.as_bytes())])?==1,"stale owner");
        check_quota(&tx)?;
        authority.check(&self.identity)?;
        tx.commit()?;
        Ok(())
    }
}
