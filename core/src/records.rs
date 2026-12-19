use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::project::{Error, Project, Reference, Result, TargetRef};

mod coverage;
mod custom;
mod delivery;
mod lifecycle;
mod registration;
mod schema;
mod spool;
pub use spool::{Seal, Spool};

pub use custom::{CustomSchema, CustomSchemas};
pub use schema::{FieldSchema, FieldType, RecordSchema};

#[cfg(test)]
mod tests;

pub const MAX_RECORD_BYTES: usize = crate::project::MAX_VALUE_BYTES;
pub const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_BATCH_RECORDS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clock {
    pub id: String,
    pub ticks_per_second: u64,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordTime {
    pub clock: String,
    pub start: i64,
    pub end: Option<i64>,
    pub uncertainty: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub schema: String,
    pub schema_version: u32,
    pub subject: String,
    pub time: Option<RecordTime>,
    pub function: Option<String>,
    pub location: Option<String>,
    pub operation: Option<String>,
    pub payload: Value,
}

impl Record {
    /// count the complete record as compact json under the project byte and
    /// nesting limits. source and schema validation still happen on append.
    pub fn encoded_len(&self) -> Result<usize> {
        crate::project::write_bounded(self, std::io::sink())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceDefinition {
    pub id: String,
    pub target: Option<TargetRef>,
    pub schemas: Vec<RecordSchema>,
    pub clocks: Vec<Clock>,
    pub interpretation: String,
    pub metadata: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct IngestOutcome {
    pub inserted: usize,
    pub replayed: usize,
    pub revision: u64,
}

#[derive(Clone, Debug)]
pub struct SourceHandle {
    pub(crate) project: Project,
    pub(crate) run: String,
    pub(crate) id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceStatus {
    pub definition: SourceDefinition,
    pub ready: bool,
    pub closed: bool,
    pub cutoff: Option<u64>,
    pub outcome: Option<Value>,
    pub gap_count: u64,
}

impl SourceHandle {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn run(&self) -> Reference {
        Reference {
            project: self.project.id().to_owned(),
            id: self.run.clone(),
        }
    }

    pub fn definition(&self) -> Result<SourceDefinition> {
        self.project.with_connection(|connection| {
            let body: String = connection
                .query_row(
                    "SELECT definition FROM sources WHERE run=?1 AND id=?2",
                    params![self.run, self.id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| Error::NotFound(format!("source {}", self.id)))?;
            Ok(serde_json::from_str(&body)?)
        })
    }
}

impl Project {
    pub fn source(&self, run: &Reference, id: &str) -> Result<SourceHandle> {
        self.check_reference(run)?;
        crate::project::validate_id(id)?;
        let handle = SourceHandle {
            project: self.clone(),
            run: run.id.clone(),
            id: id.to_owned(),
        };
        handle.definition()?;
        Ok(handle)
    }
}
