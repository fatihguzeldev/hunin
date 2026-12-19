use super::{Result, State, fingerprint};
use crate::sidecar::text;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

pub(in crate::sidecar) enum Admission<'a> {
    Start(&'a Value),
    Resume,
}

impl State {
    /// reserve all keys before dispatch. never execute a child through the
    /// public single-trial path, even while its coordinator is stopped.
    pub fn reserve(&mut self, kind: &str, a: &Value) -> Result<Option<Value>> {
        let mut frozen = a.clone();
        frozen.as_object_mut().ok_or("object")?.remove("wait_ms");
        let id = text(a, "request_id")?;
        let digest = fingerprint(&Value::Array(vec![json!(kind), frozen]));
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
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
            "UPDATE requests SET answer=?1
             WHERE scope=?2 AND id=?3 AND group_id=?4
               AND json_extract(answer,'$.phase')='unstarted'
               AND NOT EXISTS (
                   SELECT 1 FROM objects WHERE scope=?2 AND kind='stop' AND id=?4
               )",
            params![body.to_string(), self.scope, id, group],
        )?;
        Ok(count == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

impl State {
    // serialize stop acceptance with progress updates and the final answer.
    // once accepted, cancellation wins even if the scan is already finishing.
    pub fn cancel_profile(&self, id: &str, run: &str) -> Result<()> {
        if self.db.execute(
            "UPDATE requests SET answer=json_set(answer,'$.cancel_requested',json('true'))
             WHERE scope=? AND id=? AND kind='measure'
             AND json_extract(answer,'$.receipt.kind')='profile'
             AND json_extract(answer,'$.receipt.run')=?
             AND json_extract(answer,'$.status') IN ('accepted','pending')",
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
