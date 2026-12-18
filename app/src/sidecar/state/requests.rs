use super::{Result, State, fingerprint};
use crate::sidecar::text;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

impl State {
    /// Reserve all keys before dispatch. Never execute a child through the
    /// public single-trial path, even while its coordinator is stopped.
    pub fn reserve(&mut self, kind: &str, a: &Value) -> Result<Option<Value>> {
        let mut frozen = a.clone();
        frozen.as_object_mut().ok_or("object")?.remove("wait_ms");
        let id = text(a, "request_id")?;
        let digest = fingerprint(&Value::Array(vec![json!(kind), frozen]));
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

    // Admission and a concurrent stop have one order across stdio clients.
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
