use super::{Result, State, fingerprint};
use crate::sidecar::text;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

pub(in crate::sidecar) enum Admission<'a> {
    Start(&'a Value),
    Resume,
}

pub(in crate::sidecar) fn request_digest(kind: &str, a: &Value) -> Result<String> {
    let mut frozen = a.clone();
    frozen.as_object_mut().ok_or("object")?.remove("wait_ms");
    Ok(fingerprint(&Value::Array(vec![json!(kind), frozen])))
}

impl State {
    // recover just the input fingerprints, never a second copy of the command
    // or its data. verify the original caller intent before consulting disk.
    pub fn replay_input(&self, kind: &str, a: &mut Value) -> Result<Option<Value>> {
        let id = text(a, "request_id")?.to_owned();
        let digest: Option<String> = self
            .db
            .query_row(
                "SELECT digest FROM requests WHERE scope=? AND id=?",
                params![self.scope, id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(digest) = digest else {
            return Ok(None);
        };
        let input = self
            .get("input", &id)?
            .ok_or("conflict: request key already reserved")?;
        match kind {
            "measure" => a["intent"]["files"] = input,
            "import_file" => a["signature"] = input,
            _ => return Err("unexpected file request".into()),
        }
        if digest != request_digest(kind, a)? {
            return Err("conflict: request key already reserved".into());
        }
        self.receipt(&id)
    }

    /// reserve all keys before dispatch. never execute a child through the
    /// public single-trial path, even while its coordinator is stopped.
    pub fn reserve(&mut self, kind: &str, a: &Value) -> Result<Option<Value>> {
        self.reserve_with(kind, a, |_| Ok(None))
    }

    // the first signal and its request key must become visible together.
    pub fn reserve_with(
        &self,
        kind: &str,
        a: &Value,
        enqueue: impl FnOnce(&Self) -> Result<Option<Value>>,
    ) -> Result<Option<Value>> {
        let id = text(a, "request_id")?;
        let digest = request_digest(kind, a)?;
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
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
        let input = match kind {
            "measure" if a["intent"]["kind"] == "record" => Some(&a["intent"]["files"]),
            "import_file" => Some(&a["signature"]),
            _ => None,
        };
        if let Some(input) = input {
            tx.execute(
                "INSERT INTO objects VALUES(?,?,?,?)",
                params![self.scope, "input", id, input.to_string()],
            )?;
        }
        if kind == "measure" && a["intent"]["kind"] == "ordered" {
            tx.execute(
                "INSERT INTO objects VALUES(?,?,?,?)",
                params![self.scope, "group", id, a.to_string()],
            )?;
            for trial in a["intent"]["trials"].as_array().ok_or("missing trials")? {
                let key = text(trial, "request_id")?;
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
        let reply = enqueue(self)?;
        if let Some(answer) = &reply {
            self.record(id, answer)?;
        }
        tx.commit()?;
        Ok(reply)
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

    // publish the result before another controller can claim this slot.
    // a late acknowledgment must never consume a newer command.
    pub fn ack_command(&self, launch: &str, command: &Value, reply: &Value) -> Result<()> {
        let id = text(command, "request_id")?;
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        if tx.execute(
            "DELETE FROM objects WHERE scope=? AND kind='command' AND id=? AND body=?",
            params![self.scope, launch, command.to_string()],
        )? != 1
        {
            return Err("conflict: command no longer in flight".into());
        }
        self.record(id, reply)?;
        tx.commit()?;
        Ok(())
    }

    /// a second client must see the queued receipt even after the worker
    /// has consumed its dispatch token and before it starts the first trial.
    pub fn queue(&self, id: &str, dispatch: &Value, admission: Admission<'_>) -> Result<()> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        match admission {
            Admission::Start(answer) => self.record(id, answer)?,
            Admission::Resume => {
                let prior = self.receipt(id)?.ok_or("unknown coordination")?;
                if prior["phase"] != "stopped" && prior["status"] != "uncertain" {
                    return Err("busy".into());
                }
                tx.execute(
                    "DELETE FROM objects WHERE scope=? AND kind='stop' AND id=?",
                    params![self.scope, id],
                )?;
                self.record(
                    id,
                    &json!({
                        "status": "accepted", "phase": "queued",
                        "receipt": {"request_id":id, "coordination":id}
                    }),
                )?;
            }
        }
        if !self.try_put("dispatch", id, dispatch)? {
            return Err("busy".into());
        }
        tx.commit()?;
        Ok(())
    }

    // admission and a concurrent stop have one order across stdio clients.
    pub fn admit(&self, group: &str, id: &str) -> Result<bool> {
        let body = json!({
            "status":"pending", "phase":"starting",
            "receipt":{"request_id":id,"coordination":group}
        });
        let count = self.db.execute(
            include_str!("start_request.sql"),
            params![body.to_string(), self.scope, id, group],
        )?;
        Ok(count == 1)
    }

    // serialize stop acceptance with progress updates and the final answer.
    // once accepted, cancellation wins even if the scan is already finishing.
    pub fn cancel_profile(&self, id: &str, run: &str) -> Result<()> {
        if self.db.execute(
            include_str!("cancel_profile.sql"),
            params![self.scope, id, run],
        )? != 1
        {
            return Err("profile request is not active in this run".into());
        }
        Ok(())
    }
    pub fn profile_step(&self, id: &str, reply: &Value) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE requests SET answer=? WHERE scope=? AND id=?
             AND json_extract(answer,'$.cancel_requested') IS NULL",
            params![reply.to_string(), self.scope, id],
        )? == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_failed_ack_preserves_the_slot_and_a_stale_ack_cannot_clear_its_successor() {
        let tmp = tempfile::tempdir().unwrap();
        let state = State::writer(tmp.path(), None).unwrap();
        let other = state.peer().unwrap();
        let command = json!({"request_id":"first","action":"sample"});
        let next = json!({"request_id":"second","action":"finish"});
        let pending = json!({"status":"uncertain","phase":"unconfirmed"});
        let done = json!({"status":"committed","phase":"sampled"});
        state
            .reserve_with("control", &command, |s| {
                assert!(s.try_put("command", "launch", &command)?);
                Ok(Some(pending.clone()))
            })
            .unwrap();
        state
            .db
            .execute_batch(
                "CREATE TRIGGER fail_ack BEFORE UPDATE OF answer ON requests
             BEGIN SELECT RAISE(ABORT, 'host acknowledgement unavailable'); END;",
            )
            .unwrap();
        let error = state.ack_command("launch", &command, &done).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("host acknowledgement unavailable")
        );
        assert_eq!(other.receipt("first").unwrap().unwrap(), pending);
        assert!(!other.try_put("command", "launch", &next).unwrap());
        state.db.execute_batch("DROP TRIGGER fail_ack").unwrap();
        state.ack_command("launch", &command, &done).unwrap();
        assert_eq!(other.receipt("first").unwrap().unwrap(), done);
        assert!(other.try_put("command", "launch", &next).unwrap());
        assert!(state.ack_command("launch", &command, &pending).is_err());
        assert_eq!(other.get("command", "launch").unwrap().unwrap(), next);
        assert_eq!(other.receipt("first").unwrap().unwrap(), done);
    }

    #[test]
    fn resume_owns_the_handoff_even_after_the_dispatch_token_is_consumed() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::writer(tmp.path(), None).unwrap();
        let other = state.peer().unwrap();
        state
            .reserve(
                "measure",
                &json!({
                    "request_id":"g", "intent":{"kind":"ordered","trials":[{"request_id":"x"}]}
                }),
            )
            .unwrap();
        let stopped = json!({"status":"pending","phase":"stopped"});
        state.record("g", &stopped).unwrap();
        state.put("stop", "g", &json!(true)).unwrap();
        state.put("dispatch", "g", &json!({"token":"old"})).unwrap();
        let dispatch = json!({"token":"new"});
        assert!(other.queue("g", &dispatch, Admission::Resume).is_err());
        assert_eq!(state.receipt("g").unwrap().unwrap(), stopped);
        assert!(!state.admit("g", "x").unwrap());

        state.remove("dispatch", "g").unwrap();
        state.queue("g", &dispatch, Admission::Resume).unwrap();
        let owner = std::fs::File::create(state.owner_path("g").unwrap()).unwrap();
        owner.lock().unwrap();
        state.remove("dispatch", "g").unwrap();
        assert_eq!(other.receipt("g").unwrap().unwrap()["phase"], "queued");
        assert_eq!(
            other
                .queue("g", &dispatch, Admission::Resume)
                .unwrap_err()
                .to_string(),
            "busy"
        );
        assert!(state.get("dispatch", "g").unwrap().is_none());
        assert!(state.admit("g", "x").unwrap());
        assert!(!other.admit("g", "x").unwrap());
    }

    #[test]
    fn group_reservations_are_atomic_and_block_independent_dispatch() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = State::writer(tmp.path(), None).unwrap();
        let mut a = json!({"request_id":"group","intent":{"kind":"ordered","trials":[{"request_id":"x"},{"request_id":"x"}]}});
        s.reserve("measure", &json!({"request_id":"old"})).unwrap();
        s.record("old", &json!({"status":"terminal"})).unwrap();
        for collision in ["x", "group", "old"] {
            a["intent"]["trials"][1]["request_id"] = json!(collision);
            let conflict = s.reserve("measure", &a).unwrap_err();
            assert_eq!(crate::sidecar::error(conflict)["error"]["code"], "conflict");
            assert!(s.receipt("x").unwrap().is_none());
            assert!(s.receipt("group").unwrap().is_none());
            assert!(s.get("group", "group").unwrap().is_none());
            assert_eq!(s.receipt("old").unwrap().unwrap()["status"], "terminal");
        }
        a["intent"]["trials"][1]["request_id"] = json!("y");
        assert!(s.reserve("measure", &a).unwrap().is_none());
        assert!(s.reserve("measure", &json!({"request_id":"y"})).is_err());
        s.record("group", &json!({"status":"pending"})).unwrap();
        a["wait_ms"] = json!(500);
        assert_eq!(
            s.reserve("measure", &a).unwrap().unwrap()["status"],
            "pending"
        );
    }
}
