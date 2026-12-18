use super::entry::Publication;
use super::{Permission, Store, entry, input, invalid, one, string};
use crate::{
    control::CALLER,
    project::{self, Error, ProjectBinding, Result, bump_revision, encode_bounded},
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn key(id: &str) -> Result<()> {
    if !crate::control::is_sidecar_request_id(id) {
        return Err(invalid("request key"));
    }
    Ok(())
}

fn digest(intent: &Value) -> Result<[u8; 32]> {
    let mut normalized = intent.clone();
    input::normalize(&mut normalized, 0)?;
    Ok(Sha256::new()
        .chain_update(b"hunin.knowledge/1\0")
        .chain_update(encode_bounded(&normalized)?)
        .finalize()
        .into())
}

pub(crate) fn guard_key(db: &Connection, id: &str) -> Result<()> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM knowledge_receipts WHERE id=?)",
        [id],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(Error::Conflict("request key bound to knowledge".into()));
    }
    Ok(())
}

fn prior(db: &Connection, id: &str, hash: &[u8]) -> Result<Option<Value>> {
    let row = db
        .query_row(
            "SELECT body,digest=?2 AND normalization=1 FROM knowledge_receipts WHERE id=?1",
            params![id, hash],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
        )
        .optional()?;
    if let Some((body, true)) = row {
        return Ok(Some(serde_json::from_str(&body)?));
    }
    if row.is_some()
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_requests WHERE caller=? AND id=?)",
            params![CALLER, id],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(Error::Conflict("request key already bound".into()));
    }
    Ok(None)
}

fn defaults(batch: &mut Value) -> Result<()> {
    input::normalize(batch, 0)?;
    let entries = batch
        .get_mut("entries")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("entries"))?;
    if entries.len() > 32 {
        return Err(Error::Limit("entries".into()));
    }
    for item in entries {
        let m = item.as_object_mut().ok_or_else(|| invalid("entry"))?;
        for k in ["links", "replaces", "selectors"] {
            m.entry(k).or_insert(json!([]));
        }
        m.entry("withdrawn").or_insert(json!(false));
    }
    Ok(())
}

impl Store {
    pub fn receipt(&self, id: &str) -> Result<Option<Value>> {
        key(id)?;
        self.read(|db| {
            let item = one(db, "SELECT body FROM knowledge_receipts WHERE id=?", [id])?;
            if let Some(receipt) = &item {
                self.authorize_receipt(db, receipt)?
            }
            Ok(item)
        })
    }
    /// The next page starts strictly before the last returned revision.
    pub fn receipts(
        &self,
        home: Option<&str>,
        entry: Option<&str>,
        before: Option<u64>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        if !(1..=64).contains(&limit) {
            return Err(invalid("receipt limit"));
        }
        // An absent cursor includes every revision, even the last writable one.
        let through = before.map_or(i64::MAX as u64, |revision| revision.saturating_sub(1));
        self.read(|db| {
            let mut statement = db.prepare(
                "SELECT body FROM knowledge_receipts r WHERE revision<=?1
                 AND (?2 IS NULL OR json_extract(body,'$.investigation')=?2 OR EXISTS(
                     SELECT 1 FROM knowledge_entries WHERE revision=r.revision AND home=?2
                 ))
                 AND (?3 IS NULL OR revision=(SELECT revision FROM knowledge_entries WHERE id=?3))
                 ORDER BY revision DESC LIMIT ?4",
            )?;
            let mut rows = statement.query(params![through, home, entry, limit])?;
            let mut receipts = Vec::new();
            let mut bytes = 2;
            while let Some(row) = rows.next()? {
                let raw: String = row.get(0)?;
                bytes += raw.len() + usize::from(!receipts.is_empty());
                if bytes > 64 * 1024 {
                    break;
                }
                let item = serde_json::from_str(&raw)?;
                self.authorize_receipt(db, &item)?;
                receipts.push(item);
            }
            Ok(receipts)
        })
    }

    /// Submit participant statements. Only app-owned paths can publish derived entries.
    pub fn write(&self, binding: &ProjectBinding, id: &str, mut batch: Value) -> Result<Value> {
        defaults(&mut batch)?;
        let intent = json!({"action":"contribute","batch":batch});
        self.commit(binding, id, &intent, batch, Publication::Participant)
    }
    /// Host API for already validated, immutable app results.
    pub fn publish(&self, binding: &ProjectBinding, id: &str, mut batch: Value) -> Result<Value> {
        defaults(&mut batch)?;
        let intent = json!({"action":"publish","batch":batch});
        self.commit(binding, id, &intent, batch, Publication::Host)
    }
    /// Check the frozen intent before accessing mutable material.
    pub fn prepare_write(
        &self,
        binding: &ProjectBinding,
        id: &str,
        intent: &Value,
    ) -> Result<Option<Value>> {
        key(id)?;
        self.project.check_binding(binding)?;
        let hash = digest(intent)?;
        self.read(|db| {
            let receipt = prior(db, id, &hash)?;
            if let Some(item) = &receipt {
                self.authorize_receipt(db, item)?
            } else {
                self.require(if intent["action"] == "register" {
                    Permission::Register
                } else {
                    Permission::Contribute
                })?;
                if matches!(intent["action"].as_str(), Some("retain" | "materialize"))
                    || intent["source"]["kind"] == "manifest"
                {
                    self.require(Permission::Artifact)?
                }
                if let Some(batch) = intent.get("batch") {
                    self.authorize_write(db, batch)?
                }
            }
            Ok(receipt)
        })
    }
    /// Trusted app publication after preparation. Never accept a participant's
    /// choice of digest input separately from their submitted operation.
    pub fn commit_write(
        &self,
        binding: &ProjectBinding,
        id: &str,
        intent: &Value,
        mut batch: Value,
    ) -> Result<Value> {
        defaults(&mut batch)?;
        self.commit(binding, id, intent, batch, Publication::Host)
    }
    fn commit(
        &self,
        binding: &ProjectBinding,
        id: &str,
        intent: &Value,
        batch: Value,
        publication: Publication,
    ) -> Result<Value> {
        key(id)?;
        self.project.check_binding(binding)?;
        let hash = digest(intent)?;
        encode_bounded(&batch)?;
        self.authorized()?;
        let receipt = self.project.transaction(|tx| {
            if let Some(receipt) = prior(tx, id, &hash)? {
                self.authorize_receipt(tx, &receipt)?;
                return Ok(receipt);
            }
            self.authorize_write(tx, &batch)?;
            let revision = bump_revision(tx)?;
            let (home, entries) = append(tx, binding, batch, revision, publication)?;
            let receipt = json!({
                "project": binding,
                "revision": revision,
                "request_id": id,
                "investigation": home,
                "entries": entries
            });
            tx.execute(
                "INSERT INTO knowledge_receipts(id,revision,body,digest) VALUES(?,?,?,?)",
                params![id, revision, encode_bounded(&receipt)?, hash],
            )?;
            self.authorized()?;
            Ok(receipt)
        })?;
        self.authorized()?;
        Ok(receipt)
    }
}

fn append(
    tx: &Transaction<'_>,
    binding: &ProjectBinding,
    mut batch: Value,
    revision: u64,
    publication: Publication,
) -> Result<(Option<String>, Vec<Value>)> {
    entry::fields(&batch, &["entries", "new_investigation"])?;
    let home = if let Some(new) = batch.get("new_investigation") {
        entry::fields(new, &["name", "metadata"])?;
        let name = string(new, "name")?;
        project::validate_name(name)?;
        let metadata = new.get("metadata").ok_or_else(|| invalid("metadata"))?;
        Some(project::allocate_investigation(
            tx, name, metadata, revision,
        )?)
    } else {
        None
    };
    let items = batch["entries"]
        .as_array_mut()
        .ok_or_else(|| invalid("entries"))?;
    if items.is_empty() && home.is_none() {
        return Err(invalid("empty batch"));
    }
    let mut used = items.is_empty();
    let mut refs = vec![];
    for (slot, item) in items.iter_mut().enumerate() {
        if item["investigation"] == json!({"new":true}) {
            item["investigation"] = json!(home.as_ref().ok_or_else(|| invalid("new home"))?);
            used = true;
        }
        entry::insert(tx, binding, item, revision, &refs, publication).map_err(|e| match e {
            Error::Invalid(msg) => Error::Invalid(format!("slot {slot}: {msg}")),
            other => other,
        })?;
        refs.push(json!({"id":item["entry_id"],"kind":item["kind"]}));
    }
    if home.is_some() && !used {
        return Err(invalid("unused investigation"));
    }
    encode_bounded(&batch)?;
    Ok((home, refs))
}
