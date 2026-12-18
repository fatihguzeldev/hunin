//! a deliberately small portable file format. schemas and authorizations are
//! supplied by the pinned invocation, never by the retained bytes.
use hunin_core::{
    knowledge::parse,
    project::{Error, Result},
    records::{MAX_BATCH_RECORDS, Record},
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    id: String,
    schema: String,
    subject: String,
    payload: Value,
}

pub(super) fn decode(bytes: &[u8]) -> Result<Vec<Record>> {
    let rows: Vec<Row> = serde_json::from_value(parse(bytes)?)?;
    if rows.len() > MAX_BATCH_RECORDS {
        return Err(Error::Limit("import exceeds 256 rows".into()));
    }
    let mut ids = BTreeSet::new();
    rows.into_iter()
        .map(|r| {
            if !ids.insert(r.id.clone()) {
                return Err(Error::Conflict("duplicate import record".into()));
            }
            Ok(Record {
                id: r.id,
                schema: r.schema,
                schema_version: 1,
                subject: r.subject,
                payload: r.payload,
                time: None,
                operation: None,
                location: None,
                function: None,
            })
        })
        .collect()
}
