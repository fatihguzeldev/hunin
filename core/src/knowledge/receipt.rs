//! Bind the request key to the normalized intent before looking up or recording a receipt.
use super::{Store, input, invalid, one};
use crate::{
    control::CALLER,
    project::{Error, ProjectBinding, Result, encode_bounded},
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn validate_key(id: &str) -> Result<()> {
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

pub(super) struct ReceiptKey<'a> {
    binding: &'a ProjectBinding,
    id: &'a str,
    hash: [u8; 32],
}

impl ReceiptKey<'_> {
    pub(super) fn record(
        &self,
        tx: &Transaction<'_>,
        revision: u64,
        home: Option<String>,
        entries: Vec<Value>,
    ) -> Result<Value> {
        let receipt = json!({
            "project": self.binding,
            "revision": revision,
            "request_id": self.id,
            "investigation": home,
            "entries": entries
        });
        tx.execute(
            "INSERT INTO knowledge_receipts(id,revision,body,digest) VALUES(?,?,?,?)",
            params![self.id, revision, encode_bounded(&receipt)?, self.hash],
        )?;
        Ok(receipt)
    }
}

impl Store {
    pub(super) fn receipt_key<'a>(
        &self,
        binding: &'a ProjectBinding,
        id: &'a str,
        intent: &Value,
    ) -> Result<ReceiptKey<'a>> {
        validate_key(id)?;
        self.project.check_binding(binding)?;
        Ok(ReceiptKey {
            binding,
            id,
            hash: digest(intent)?,
        })
    }

    pub(super) fn prior_receipt(
        &self,
        db: &Connection,
        key: &ReceiptKey<'_>,
    ) -> Result<Option<Value>> {
        let row = db
            .query_row(
                "SELECT body,digest=?2 AND normalization=1 FROM knowledge_receipts WHERE id=?1",
                params![key.id, key.hash],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
            )
            .optional()?;
        if let Some((body, true)) = row {
            let receipt = serde_json::from_str(&body)?;
            self.authorize_receipt(db, &receipt)?;
            return Ok(Some(receipt));
        }
        if row.is_some()
            || db.query_row(
                "SELECT EXISTS(SELECT 1 FROM control_requests WHERE caller=? AND id=?)",
                params![CALLER, key.id],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Err(Error::Conflict("request key already bound".into()));
        }
        Ok(None)
    }

    pub fn receipt(&self, id: &str) -> Result<Option<Value>> {
        validate_key(id)?;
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
}
