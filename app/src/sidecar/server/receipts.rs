//! a host reservation proves admission only. complete a missing answer from
//! the project only when the operation, binding and original intent agree.
use super::*;
use hunin_core::control::Controller;

impl Server {
    pub(in crate::sidecar) fn resolve(
        &self,
        s: &State,
        b: &ProjectBinding,
        id: &str,
        prior: Value,
    ) -> Result<Value> {
        if matches!(prior["status"].as_str(), Some("pending" | "uncertain"))
            && prior["receipt"]["launch"].is_string()
        {
            return control::recover_live(&self.config.data_root, b, &prior);
        }
        if prior["status"] == "uncertain"
            && prior["receipt"]["kind"] == "direct"
            && let Ok(project) = self.reader(b)
            && let Ok(job) = Controller::new(project.clone()).recorded_request(id)
            && job.action == "launch"
        {
            return execution::report(&project, &job, &job.arguments["intent"]);
        }
        if prior["status"] == "uncertain"
            && prior["receipt"]["kind"] == "save"
            && let Some(digest) = s.digest("save", id)?
            && let Ok(project) = self.reader(b)
            && let Ok(Some(receipt)) = Store::new(project).submission_receipt(id, &digest)
        {
            return Ok(json!({"status":"committed","receipt":receipt}));
        }
        if prior["status"] == "uncertain"
            && prior["receipt"]["kind"] == "import_file"
            && let Ok(Some(reply)) = self.closed_import(s, b, id)
        {
            return Ok(reply);
        }
        if prior["status"] == "uncertain"
            && let Some(proof) = s.get("submission", id)?
            && let Ok(digest) = serde_json::from_value(proof)
            && let Ok(project) = self.reader(b)
            && let Ok(Some(outcome)) =
                Controller::new(project.clone()).matching_submission(id, &digest)
        {
            let mut reply = control::response(&outcome);
            if prior["receipt"]["kind"] == "control"
                && matches!(outcome.action.as_str(), "create_run" | "reconcile")
            {
                reply["receipt"]["action"] = json!(outcome.action);
                return Ok(reply);
            }
            // an observation can fail before its first phase records a run id.
            if outcome.action == "attach"
                && outcome.state == "failed"
                && s.digest("measure", id)?.is_some()
            {
                let mut intent = project.run_conditions(&outcome.run)?;
                intent["kind"] = json!("observe");
                execution::coverage(&mut reply, &intent);
                reply["view"] = json!(project.revision()?);
                return Ok(reply);
            }
        }
        // the phase was published by the dispatched owner. a completed launch
        // survives a lost final host write, but a bare key is never sufficient.
        if prior["phase"] == "owner_lost"
            && s.digest("measure", id)?.is_some()
            && let Some(phase) = s.get("phase", id)?
            && let Ok(project) = self.reader(b)
            && let Ok(job) = Controller::new(project.clone()).recorded_request(id)
            && job.action == "launch"
            && control::matches_dispatch(&phase, &job)
            && matches!(
                job.state.as_str(),
                "succeeded" | "failed" | "cancelled" | "reconciled"
            )
        {
            let mut answer = execution::report(&project, &job, &job.arguments["intent"])?;
            answer["limits"]["host_receipt"] = json!("unconfirmed");
            return Ok(answer);
        }
        Ok(prior)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn committed_save_survives_a_failed_host_write_and_reconnect() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let config = root.join("host.json");
        std::fs::write(&config, json!({"data_root":root}).to_string()).unwrap();
        let open = || Server::new(Some(config.clone()), Default::default()).unwrap();
        let project = Project::create(root, "fixture").unwrap();
        let binding = project.binding();
        State::writer(root, Some(&binding)).unwrap();
        let db = Connection::open(root.join("sidecar.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER fail_ack BEFORE UPDATE OF answer ON requests
            BEGIN SELECT RAISE(ABORT, 'host acknowledgement unavailable'); END;",
        )
        .unwrap();
        let key = Project::new_id().unwrap();
        let args = json!({"project":binding,"request_id":key,"kind":"question","text":"where?",
            "new_investigation":{"name":"batch","metadata":{}}});
        let lookup = json!({"project":binding,"lookup":{"request_id":key}});
        let revision = project.revision().unwrap();
        let reply = open().request("save", args.clone());
        assert_eq!(reply["status"], "committed", "{reply}");
        assert_eq!(reply["limits"]["host_receipt"], "unconfirmed");
        assert_eq!(reply["receipt"]["request_id"], key);
        assert_eq!(reply["receipt"]["entries"].as_array().unwrap().len(), 1);
        db.execute_batch("DROP TRIGGER fail_ack; BEGIN IMMEDIATE;")
            .unwrap();
        // both paths are reads, even while another writer owns the host journal.
        let found = open().request("open", lookup.clone());
        assert_eq!(found["status"], "committed", "{found}");
        assert_eq!(found["receipt"], reply["receipt"]);
        assert_eq!(open().request("save", args.clone()), found);
        let mut changed = args.clone();
        changed["text"] = json!("when?");
        assert_eq!(open().request("save", changed)["error"]["code"], "conflict");
        db.execute_batch("ROLLBACK;").unwrap();
        assert_eq!(project.revision().unwrap(), revision + 1);
        let mut state = State::writer(root, Some(&binding)).unwrap();
        let mut reserved = args;
        let other = Project::new_id().unwrap();
        reserved["request_id"] = json!(other);
        state.reserve("save", &reserved).unwrap();
        let other_lookup = json!({"project":binding,"lookup":{"request_id":other}});
        assert_eq!(
            open().request("open", other_lookup.clone())["status"],
            "uncertain"
        );
        // sharing a key with an independently written project entry is insufficient.
        Store::new(project.clone())
            .write(
                &binding,
                &other,
                json!({
                    "new_investigation":{"name":"other","metadata":{}}, "entries":[]
                }),
            )
            .unwrap();
        assert_eq!(open().request("open", other_lookup)["status"], "uncertain");
        assert_eq!(open().request("save", reserved)["status"], "uncertain");
        assert_eq!(project.revision().unwrap(), revision + 2);
    }

    #[test]
    fn a_create_run_receipt_requires_the_exact_project_submission() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let config = root.join("host.json");
        std::fs::write(&config, json!({"data_root":root}).to_string()).unwrap();
        let open = || Server::new(Some(config.clone()), Default::default()).unwrap();
        let project = Project::create(root, "fixture").unwrap();
        let binding = project.binding();
        let state = State::writer(root, Some(&binding)).unwrap();
        let db = Connection::open(root.join("sidecar.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER fail_ack BEFORE UPDATE OF answer ON requests
            BEGIN SELECT RAISE(ABORT, 'host acknowledgement unavailable'); END;",
        )
        .unwrap();
        let key = Project::new_id().unwrap();
        let args = json!({"project":binding,"request_id":key,"action":"create_run","details":{"label":"test"}});
        let lookup = json!({"project":binding,"lookup":{"request_id":key}});
        let reply = open().request("control", args.clone());
        let revision = project.revision().unwrap();
        assert_eq!(reply["status"], "terminal", "{reply}");
        assert_eq!(reply["phase"], "succeeded");
        assert_eq!(reply["limits"]["host_receipt"], "unconfirmed");
        assert_eq!(
            open().request("open", lookup.clone())["receipt"],
            reply["receipt"]
        );
        assert_eq!(open().request("control", args)["receipt"], reply["receipt"]);
        state
            .put("submission", &key, &json!([0u8; 32].as_slice()))
            .unwrap();
        assert_eq!(open().request("open", lookup)["status"], "uncertain");
        assert_eq!(project.revision().unwrap(), revision);
    }

    #[test]
    fn sqlite_contention_is_busy_before_admission_even_when_wrapped() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lock.sqlite");
        let writer = Connection::open(&db).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let contender = Connection::open(db).unwrap();
        contender.busy_timeout(std::time::Duration::ZERO).unwrap();
        let busy = || contender.execute_batch("BEGIN IMMEDIATE").unwrap_err();
        for e in [
            error(busy().into()),
            error(hunin_core::project::Error::Sqlite(busy()).into()),
            error(crate::Error::Core(busy().into()).into()),
        ] {
            assert_eq!(e["error"]["code"], "busy", "{e}");
            assert_eq!(e["error"]["commit"], "none");
        }
    }
}
