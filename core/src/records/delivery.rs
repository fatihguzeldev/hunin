use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    IngestOutcome, MAX_BATCH_BYTES, MAX_BATCH_RECORDS, Record, RecordSchema, SourceDefinition,
    SourceHandle, schema::validate_record,
};
use crate::project::{self, Error, Project, Reference, Result};

struct PreparedRow<'a> {
    record: &'a Record,
    schema: &'a RecordSchema,
    singleton: bool,
    body: String,
}

fn prepare<'a>(
    definition: &'a SourceDefinition,
    records: &'a [Record],
) -> Result<Vec<PreparedRow<'a>>> {
    let custom = definition.custom_schemas()?;
    let mut indices = BTreeMap::new();
    let mut rows = Vec::with_capacity(records.len());
    let mut total = 0_usize;
    for (row, record) in records.iter().enumerate() {
        let contract = custom.get(&record.schema);
        if let Some(contract) = contract {
            let index = indices.entry(&record.schema).or_insert(0);
            contract.validate_row(row, &record.schema, *index, &record.payload)?;
            *index += 1;
        }
        let schema = validate_record(record, definition)?;
        let body = project::encode_bounded(record)?;
        total = total
            .checked_add(body.len())
            .ok_or_else(|| Error::Limit("batch size overflow".into()))?;
        if total > MAX_BATCH_BYTES {
            return Err(Error::Limit("batch exceeds 4 mib".into()));
        }
        rows.push(PreparedRow {
            record,
            schema,
            body,
            singleton: contract.is_some_and(|c| !c.many()),
        });
    }
    Ok(rows)
}

fn batch_digest(rows: &[PreparedRow<'_>]) -> [u8; 32] {
    let mut digest = Sha256::new();
    for row in rows {
        digest.update((row.body.len() as u64).to_le_bytes());
        digest.update(row.body.as_bytes());
    }
    digest.finalize().into()
}

impl SourceHandle {
    pub fn append(&self, records: &[Record]) -> Result<IngestOutcome> {
        self.publish(None, records)
    }

    pub fn append_batch(&self, delivery_id: &str, records: &[Record]) -> Result<IngestOutcome> {
        project::validate_id(delivery_id)?;
        self.publish(Some(delivery_id), records)
    }

    fn publish(&self, delivery: Option<&str>, records: &[Record]) -> Result<IngestOutcome> {
        if records.len() > MAX_BATCH_RECORDS {
            return Err(Error::Limit("batch exceeds 256 records".into()));
        }
        self.project.recover_source_owner(&self.run, &self.id)?;
        let definition = self.definition()?;
        let rows = prepare(&definition, records)?;
        let receipt = delivery.map(|id| (id, batch_digest(&rows)));

        self.project.transaction(|tx| {
            if let Some((id, digest)) = &receipt {
                let existing: Option<(Vec<u8>, u64)> = tx
                    .query_row(
                        "SELECT digest,revision FROM delivery_batches
                     WHERE run=?1 AND source=?2 AND id=?3",
                        params![self.run, self.id, id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                if let Some((old, revision)) = existing {
                    if old.as_slice() != digest {
                        return Err(Error::Conflict(format!("delivery {id}")));
                    }
                    return Ok(IngestOutcome {
                        inserted: 0,
                        replayed: rows.len(),
                        revision,
                    });
                }
                self.require_open(tx)?;
            }
            let mut outcome = self.insert_rows(tx, &rows, receipt.is_some())?;
            if let Some((id, digest)) = receipt {
                if outcome.inserted == 0 {
                    outcome.revision = project::bump_revision(tx)?;
                }
                tx.execute(
                    "INSERT INTO delivery_batches(run,source,id,digest,record_count,revision)
                     VALUES (?1,?2,?3,?4,?5,?6)",
                    params![self.run, self.id, id, digest, rows.len(), outcome.revision],
                )?;
            }
            Ok(outcome)
        })
    }

    fn require_open(&self, tx: &Transaction<'_>) -> Result<()> {
        let closed: bool = tx.query_row(
            "SELECT closed FROM sources WHERE run=?1 AND id=?2",
            params![self.run, self.id],
            |row| row.get(0),
        )?;
        if closed {
            return Err(Error::Closed);
        }
        project::ensure_run_active(tx, &self.run)
    }

    fn insert_rows(
        &self,
        tx: &Transaction<'_>,
        rows: &[PreparedRow<'_>],
        keyed: bool,
    ) -> Result<IngestOutcome> {
        let mut inserted = 0;
        let mut revision = project::revision(tx)?;
        let mut lookup =
            tx.prepare("SELECT body FROM records WHERE run=?1 AND source=?2 AND id=?3")?;
        let mut insert_record = tx.prepare(
            "INSERT INTO records(run,source,id,schema_name,schema_version,subject,
                                 clock,start,end,uncertainty,function,location,operation,
                                 body,body_bytes,revision)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
        )?;
        let mut insert_field =
            tx.prepare("INSERT INTO record_fields(record,name,value) VALUES (?1,?2,?3)")?;
        for row in rows {
            let record = row.record;
            let old: Option<String> = lookup
                .query_row(params![self.run, self.id, record.id], |row| row.get(0))
                .optional()?;
            if let Some(old) = old {
                if old != row.body {
                    return Err(Error::Conflict(format!("observation {}", record.id)));
                }
                continue;
            }
            if row.singleton && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM records WHERE run=?1 AND source=?2 AND schema_name=?3)",
                params![self.run, self.id, record.schema],
                |row| row.get::<_, bool>(0),
            )? {
                return Err(Error::Conflict(format!("singleton {}", record.schema)));
            }
            if inserted == 0 {
                // a plain append can replay after close. a fresh delivery id already
                // required an open source, even if every observation was a replay.
                if !keyed {
                    self.require_open(tx)?;
                }
                revision = project::bump_revision(tx)?;
            }
            let time = record.time.as_ref();
            insert_record.execute(params![
                self.run,
                self.id,
                record.id,
                record.schema,
                record.schema_version,
                record.subject,
                time.map(|t| &t.clock),
                time.map(|t| t.start),
                time.and_then(|t| t.end),
                time.map(|t| t.uncertainty.to_string()),
                record.function,
                record.location,
                record.operation,
                row.body,
                row.body.len(),
                revision,
            ])?;
            let seq = tx.last_insert_rowid();
            for (name, value) in record.payload.as_object().expect("validated object") {
                if row
                    .schema
                    .fields
                    .get(name)
                    .is_some_and(|field| field.kind.supports_equality())
                {
                    insert_field.execute(params![seq, name, project::encode_bounded(value)?])?;
                }
            }
            inserted += 1;
        }
        Ok(IngestOutcome {
            inserted,
            replayed: rows.len() - inserted,
            revision,
        })
    }
}

impl Project {
    pub fn delivery(&self, run: &Reference, source: &str, id: &str, view: u64) -> Result<Value> {
        self.check_reference(run)?;
        self.with_connection(|db| {
            if view > project::revision(db)? {
                return Err(Error::Invalid("future view".into()));
            }
            let (records, revision): (u64, u64) = db
                .query_row(
                    "SELECT record_count,revision FROM delivery_batches
                 WHERE run=?1 AND source=?2 AND id=?3 AND revision<=?4",
                    params![run.id, source, id, view],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| Error::NotFound("delivery at view".into()))?;
            Ok(json!({
                "run": run.id, "source": source, "delivery": id,
                "records": records, "revision": revision
            }))
        })
    }
}
