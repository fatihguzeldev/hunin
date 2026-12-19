use super::{Result, State};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

impl State {
    pub fn digest(&self, kind: &str, id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT digest FROM requests WHERE scope=? AND kind=? AND id=?",
                params![self.scope, kind, id],
                |r| r.get(0),
            )
            .optional()?)
    }

    // losing the host acknowledgement cannot undo a completed operation.
    // a later reader without proof still sees the original reservation.
    pub fn acknowledge(&self, id: &str, answer: Value) -> Value {
        if self.record(id, &answer).is_err() && answer["status"] != "error" {
            let mut confirmed = answer;
            confirmed["limits"]["host_receipt"] = json!("unconfirmed");
            return confirmed;
        }
        answer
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
        if kind == "measure"
            && matches!(v["status"].as_str(), Some("accepted" | "pending"))
            && !matches!(v["phase"].as_str(), Some("stopped" | "unstarted"))
        {
            let owner = group.as_deref().unwrap_or(id);
            // the stdio client and its worker can both disappear before the
            // first lease. confirm the token is still unconsumed after inspection.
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
            // a visible file alone proves nothing. the owner consumes dispatch
            // only after locking it. a terminal answer can also race this read.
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
                if v["receipt"]["kind"] == "profile" {
                    v["status"] = json!("terminal");
                } else if let Some(run) = v["receipt"].get("run").cloned() {
                    v["control"] = json!([{"name":"hunin_control","arguments":{"launch":id,"run":run,"action":"recover"}}]);
                }
            }
        }
        Ok(Some(v))
    }
}

impl State {
    pub fn request_id(&self, prefix: &str) -> Result<String> {
        if prefix.is_empty() || prefix.len() > 32 || !prefix.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("expected a request id or its unique prefix".into());
        }
        let mut statement = self
            .db
            .prepare("SELECT id FROM requests WHERE scope=? AND id GLOB ? LIMIT 2")?;
        let ids = statement
            .query_map(params![self.scope, format!("{prefix}*")], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        match ids.as_slice() {
            [id] => Ok(id.clone()),
            [] => Err("request not found".into()),
            _ => Err("ambiguous request id, supply a longer prefix".into()),
        }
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
        s.reserve("measure", &json!({"request_id":"x"})).unwrap();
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
        s.reserve("measure", &request).unwrap();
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
        assert_eq!(s.reserve("measure", &request).unwrap().unwrap(), status);
    }
}
