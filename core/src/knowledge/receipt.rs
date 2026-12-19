//! bind the request key to the normalized intent before looking up or recording a receipt.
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
    submission: Option<&'a str>,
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
            "INSERT INTO knowledge_receipts(id,revision,body,digest,submission) VALUES(?,?,?,?,?)",
            params![
                self.id,
                revision,
                encode_bounded(&receipt)?,
                self.hash,
                self.submission
            ],
        )?;
        Ok(receipt)
    }
}

impl Store {
    /// bind one host submission to the same transaction as its project receipt.
    /// the normalized contribution digest still guards project-level replay.
    pub fn for_submission(mut self, id: &str, digest: String) -> Result<Self> {
        validate_key(id)?;
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid("submission digest"));
        }
        self.submission = Some((id.into(), digest));
        Ok(self)
    }

    pub fn submission_receipt(&self, id: &str, digest: &str) -> Result<Option<Value>> {
        validate_key(id)?;
        self.read(|db| {
            one(
                db,
                "SELECT body FROM knowledge_receipts WHERE id=? AND submission=?",
                [id, digest],
            )
        })
    }

    pub(super) fn receipt_key<'a>(
        &'a self,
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
            submission: match &self.submission {
                Some((key, digest)) if key == id => Some(digest),
                Some(_) => return Err(Error::Conflict("submission key changed".into())),
                None => None,
            },
        })
    }

    pub(super) fn prior_receipt(
        &self,
        db: &Connection,
        key: &ReceiptKey<'_>,
    ) -> Result<Option<Value>> {
        let row = db
            .query_row(
                "SELECT body,digest=?2 AND normalization=1 AND (?3 IS NULL OR submission IS ?3)
                 FROM knowledge_receipts WHERE id=?1",
                params![key.id, key.hash, key.submission],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
            )
            .optional()?;
        if let Some((body, true)) = row {
            let receipt = serde_json::from_str(&body)?;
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
        self.read(|db| one(db, "SELECT body FROM knowledge_receipts WHERE id=?", [id]))
    }
    /// the next page starts strictly before the last returned revision.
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
        // an absent cursor includes every revision, even the last writable one.
        let through = before.map_or(i64::MAX as u64, |revision| revision.saturating_sub(1));
        self.read(|db| {
            let mut statement = db.prepare(include_str!("receipts.sql"))?;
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
                receipts.push(item);
            }
            Ok(receipts)
        })
    }
}
