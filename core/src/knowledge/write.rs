use super::entry::Publication;
use super::{Permission, Store, entry, input, invalid, string};
use crate::project::{self, Error, ProjectBinding, Result, bump_revision, encode_bounded};
use rusqlite::Transaction;
use serde_json::{Value, json};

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
        let key = self.receipt_key(binding, id, intent)?;
        self.read(|db| {
            let receipt = self.prior_receipt(db, &key)?;
            if receipt.is_none() {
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
        let key = self.receipt_key(binding, id, intent)?;
        encode_bounded(&batch)?;
        self.authorized()?;
        let receipt = self.project.transaction(|tx| {
            if let Some(receipt) = self.prior_receipt(tx, &key)? {
                return Ok(receipt);
            }
            self.authorize_write(tx, &batch)?;
            let revision = bump_revision(tx)?;
            let (home, entries) = append(tx, binding, batch, revision, publication)?;
            let receipt = key.record(tx, revision, home, entries)?;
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
