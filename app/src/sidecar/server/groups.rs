use super::*;
use hunin_core::knowledge::retrieval::session_key;

pub(super) fn continuation(a: &Value) -> Option<&str> {
    a["cursor"].as_str()?.strip_prefix("groups.")
}

impl Server {
    pub(super) fn groups(&self, b: &ProjectBinding, a: &Value) -> Result<Value> {
        let store = Store::new(self.reader(b)?);
        let access = crate::read::ProjectRead(b);
        let reader = store.reader(session_key()?, &access);
        let (before, limit) = if let Some(token) = continuation(a) {
            only(a, "project cursor")?;
            let position = reader.resume_cursor("groups", token)?;
            (Some(position.as_i64().ok_or("invalid group cursor")?), 64)
        } else {
            only(a, "project catalog mode")?;
            (None, if a["mode"] == "browse" { 64 } else { 3 })
        };
        let mut groups = vec![];
        let mut next = None;
        if let Some(state) = State::reader(&self.config.data_root, Some(b))? {
            let ids = state.group_ids(before, limit + 1)?;
            for (_, id) in ids.iter().take(limit) {
                groups.push(state.receipt(id)?.ok_or("missing group receipt")?);
            }
            if ids.len() > limit {
                let token = reader.cursor("groups", &json!(ids[limit - 1].0))?;
                next = Some(format!("groups.{token}"));
            }
        }
        let mut reply = complete(json!({"groups":groups}));
        reply["more"] = json!(if next.is_some() { "yes" } else { "no" });
        if let Some(token) = next {
            reply["cursor"] = json!(token);
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_pages_cover_every_reservation_once_across_concurrent_insertions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = root.join("host.json");
        std::fs::write(&config, json!({"data_root":root}).to_string()).unwrap();
        let server = Server::new(Some(config), Default::default()).unwrap();
        let b = Project::create(root, "p").unwrap().binding();
        let other = Project::create(root, "other").unwrap().binding();
        let mut state = State::writer(root, Some(&b)).unwrap();
        let mut insert = || {
            let id = Project::new_id().unwrap();
            let trial = json!({"request_id":Project::new_id().unwrap()});
            let args = json!({"request_id":id,"intent":{"kind":"ordered","trials":[trial]}});
            state.reserve("measure", &args).unwrap();
            state
                .record(
                    &id,
                    &json!({"status":"terminal","phase":"succeeded","receipt":{"coordination":id}}),
                )
                .unwrap();
            id
        };
        let first = insert();
        for _ in 1..64 {
            insert();
        }
        let query = json!({"project":b,"catalog":"groups","mode":"browse"});
        let full = server.request("find", query.clone());
        assert_eq!(full["data"]["groups"].as_array().unwrap().len(), 64);
        assert!(full.get("cursor").is_none());
        let last = insert();
        let page = server.request("find", query);
        assert_eq!(page["more"], "yes");
        assert_eq!(page["data"]["groups"][0]["receipt"]["coordination"], last);
        insert();
        let cursor = &page["cursor"];
        let tail = server.request("find", json!({"project":b,"cursor":cursor}));
        assert_eq!(tail["data"]["groups"].as_array().unwrap().len(), 1);
        assert_eq!(tail["data"]["groups"][0]["receipt"]["coordination"], first);
        assert_eq!(tail["more"], "no");
        assert_eq!(
            server.request("find", json!({"project":other,"cursor":cursor}))["status"],
            "error"
        );
        assert_eq!(
            server.request(
                "find",
                json!({"project":b,"catalog":"groups","cursor":"bad"})
            )["status"],
            "error"
        );
    }
}
