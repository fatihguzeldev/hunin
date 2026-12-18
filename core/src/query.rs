use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    project::{self, Error, Project, Reference, Result},
    records::{Record, SourceHandle},
};

mod catalog;
mod checks;
mod contexts;
mod filters;
mod reader;
mod relationships;
mod selection;
mod value;

pub use catalog::*;
pub use contexts::*;
pub use reader::QueryControl;
use reader::{QueryBudget, as_i64, checked_view, query_error};
pub use relationships::*;
use value::StoredKind;
pub use value::{ValueChunk, ValueRef};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Origin {
    Captured,
    Instrumented,
    Contributed,
    Inferred,
}

impl Origin {
    fn name(&self) -> &'static str {
        match self {
            Self::Captured => "captured",
            Self::Instrumented => "instrumented",
            Self::Contributed => "contributed",
            Self::Inferred => "inferred",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RecordRef {
    pub project: String,
    pub run: String,
    pub source: String,
    pub id: String,
}

/// matches a stored JSON scalar representation, including its numeric representation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldFilter {
    pub name: String,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeFilter {
    pub clock: String,
    pub start: i64,
    pub end: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Query {
    pub run: Reference,
    pub source: Option<String>,
    pub schema: Option<String>,
    pub subject: Option<String>,
    pub function: Option<String>,
    pub location: Option<String>,
    pub operation: Option<String>,
    pub time: Option<TimeFilter>,
    pub fields: Vec<FieldFilter>,
}

impl Query {
    pub fn new(run: Reference) -> Self {
        Self {
            run,
            source: None,
            schema: None,
            subject: None,
            function: None,
            location: None,
            operation: None,
            time: None,
            fields: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct QueryLimits {
    pub max_rows: usize,
    pub max_bytes: usize,
}

impl Default for QueryLimits {
    fn default() -> Self {
        Self {
            max_rows: 128,
            max_bytes: 1024 * 1024,
        }
    }
}

impl QueryLimits {
    fn validate(self) -> Result<()> {
        if !(1..=4096).contains(&self.max_rows)
            || !(1024..=4 * 1024 * 1024).contains(&self.max_bytes)
        {
            return Err(Error::Limit(
                "query requires 1..=4096 rows and 1 kib..=4 mib result budget".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Continuation {
    binding: project::ProjectBinding,
    version: Option<u32>,
    query: Query,
    revision: u64,
    after: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordEntry {
    pub reference: RecordRef,
    pub record: Option<Record>,
    pub value: ValueRef,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordPage {
    pub revision: u64,
    pub records: Vec<RecordEntry>,
    pub continuation: Option<Continuation>,
}

impl SourceHandle {
    pub fn record_ref(&self, id: impl Into<String>) -> RecordRef {
        RecordRef {
            project: self.project.id().to_owned(),
            run: self.run.clone(),
            source: self.id.clone(),
            id: id.into(),
        }
    }
}

impl Project {
    fn check_record_ref(&self, reference: &RecordRef) -> Result<()> {
        if reference.project != self.id() {
            return Err(Error::ForeignProject);
        }
        for id in [&reference.run, &reference.source, &reference.id] {
            project::validate_id(id)?;
        }
        Ok(())
    }

    pub fn query(
        &self,
        query: &Query,
        limits: QueryLimits,
        cursor: Option<&Continuation>,
    ) -> Result<RecordPage> {
        self.query_with_control(query, limits, cursor, &QueryControl::default())
    }

    pub fn query_with_control(
        &self,
        query: &Query,
        limits: QueryLimits,
        cursor: Option<&Continuation>,
        control: &QueryControl,
    ) -> Result<RecordPage> {
        self.query_inner(query, limits, cursor, None, None, &control.budget()?)
            .map_err(query_error)
    }

    /// Read the cited publication view even on the first page. A caller
    /// selecting a schema version must keep that selection across pages.
    pub fn query_at(
        &self,
        query: &Query,
        limits: QueryLimits,
        view: u64,
        version: Option<u32>,
        cursor: Option<&Continuation>,
    ) -> Result<RecordPage> {
        if cursor.is_some_and(|c| c.revision != view)
            || version.is_some() && (query.source.is_none() || query.schema.is_none())
        {
            return Err(Error::Invalid(
                "ambiguous query view or schema version".into(),
            ));
        }
        self.query_inner(
            query,
            limits,
            cursor,
            Some(view),
            version,
            &QueryControl::default().budget()?,
        )
        .map_err(query_error)
    }

    fn query_inner(
        &self,
        query: &Query,
        limits: QueryLimits,
        cursor: Option<&Continuation>,
        view: Option<u64>,
        version: Option<u32>,
        budget: &QueryBudget,
    ) -> Result<RecordPage> {
        self.check_reference(&query.run)?;
        limits.validate()?;
        let filters = filters::compile(query, version, limits)?;
        if let Some(cursor) = cursor {
            if cursor.binding != self.binding() {
                return Err(Error::ForeignProject);
            }
            if project::encode_bounded(&cursor.query)? != project::encode_bounded(query)?
                || cursor.version != version
                || cursor.after < 0
            {
                return Err(Error::Conflict(
                    "continuation belongs to another query".into(),
                ));
            }
        }
        let mut connection = self.reader(budget)?;
        let transaction = connection.transaction()?;
        project::require_run(&transaction, &query.run.id)?;
        let revision = checked_view(&transaction, cursor.map(|c| c.revision).or(view))?;
        filters::check_scope(&transaction, query, revision, version, budget)?;
        let mut after = cursor.map_or(0, |cursor| cursor.after);
        let continuation = Continuation {
            binding: self.binding(),
            version,
            query: query.clone(),
            revision,
            after: i64::MAX,
        };
        let mut page = RecordPage {
            revision,
            records: Vec::new(),
            continuation: Some(continuation.clone()),
        };
        let mut used = encoded_size(&page)?;
        if used > limits.max_bytes {
            return Err(Error::Limit("query metadata exceeds page budget".into()));
        }
        let mut more = false;
        let mut window = transaction.prepare(
            "SELECT max(seq) FROM (
                SELECT seq FROM records WHERE run=?1 AND revision<=?2 AND seq>?3
                ORDER BY seq LIMIT 8192
             )",
        )?;
        let mut selection = transaction.prepare(&filters.sql)?;
        let mut body = transaction.prepare("SELECT body FROM records WHERE seq=?1")?;
        'windows: loop {
            budget.check()?;
            let upper: Option<i64> =
                window.query_row(params![query.run.id, revision, after], |row| row.get(0))?;
            let Some(upper) = upper else {
                break;
            };
            let bounds = [
                SqlValue::Integer(after),
                SqlValue::Integer(upper),
                SqlValue::Integer(as_i64(revision)?),
            ];
            let mut rows =
                selection.query(params_from_iter(bounds.iter().chain(&filters.arguments)))?;
            while let Some(row) = rows.next()? {
                budget.check()?;
                if page.records.len() == limits.max_rows {
                    more = true;
                    break 'windows;
                }
                let seq: i64 = row.get(0)?;
                let source: String = row.get(1)?;
                let id: String = row.get(2)?;
                let bytes: usize = row.get(3)?;
                let reference = RecordRef {
                    project: self.id().to_owned(),
                    run: query.run.id.clone(),
                    source: source.clone(),
                    id: id.clone(),
                };
                let value = self.stored_value(
                    StoredKind::Record,
                    seq,
                    (&query.run.id, Some(source)),
                    id,
                    bytes,
                    revision,
                );
                let mut entry = RecordEntry {
                    reference,
                    record: None,
                    value,
                };
                let minimum = encoded_size(&entry)? + 1;
                if used + minimum > limits.max_bytes {
                    if page.records.is_empty() {
                        return Err(Error::Limit("record reference exceeds page budget".into()));
                    }
                    more = true;
                    break 'windows;
                }
                if used + minimum + bytes <= limits.max_bytes {
                    let body: String = body.query_row([seq], |row| row.get(0))?;
                    entry.record = Some(serde_json::from_str(&body)?);
                }
                let cost = encoded_size(&entry)? + 1;
                if used + cost > limits.max_bytes {
                    return Err(Error::Limit("record encoding exceeds page budget".into()));
                }
                used += cost;
                after = seq;
                page.records.push(entry);
            }
            after = upper;
        }
        if more {
            page.continuation = Some(Continuation {
                after,
                ..continuation
            });
        } else {
            page.continuation = None;
        }
        debug_assert!(encoded_size(&page).is_ok_and(|size| size <= limits.max_bytes));
        Ok(page)
    }

    pub fn record(&self, reference: &RecordRef, view: Option<u64>) -> Result<Record> {
        self.check_record_ref(reference)?;
        let budget = QueryControl::default().budget()?;
        let mut connection = self.reader(&budget)?;
        let transaction = connection.transaction()?;
        let revision = checked_view(&transaction, view)?;
        let body: Option<String> = transaction
            .query_row(
                "SELECT body FROM records WHERE run=?1 AND source=?2 AND id=?3 AND revision<=?4",
                params![reference.run, reference.source, reference.id, revision],
                |row| row.get(0),
            )
            .optional()?;
        Ok(serde_json::from_str(&body.ok_or_else(|| {
            Error::NotFound(format!("record {}", reference.id))
        })?)?)
    }
}

fn encoded_size(value: &impl Serialize) -> Result<usize> {
    Ok(serde_json::to_vec(value)?.len())
}
