use std::io::{Read, Seek, SeekFrom};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{QueryControl, checked_view};
use crate::project::{self, Error, Project, Reference, Result};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum StoredKind {
    Record,
    Context,
    Relationship,
    Investigation,
    Run,
    Target,
    Source,
    SourceEvent,
}

impl StoredKind {
    fn table(&self) -> &'static str {
        match self {
            Self::Record => "records",
            Self::Context => "contexts",
            Self::Relationship => "relationships",
            Self::Investigation => "investigations",
            Self::Run => "runs",
            Self::Target => "targets",
            Self::Source => "sources",
            Self::SourceEvent => "source_events",
        }
    }
    fn column(&self) -> &'static str {
        match self {
            Self::Investigation => "metadata",
            Self::Run => "conditions",
            Self::Target => "identity",
            Self::Source => "definition",
            _ => "body",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValueRef {
    binding: project::ProjectBinding,
    pub project: String,
    pub run: String,
    pub id: String,
    pub source: Option<String>,
    pub bytes: usize,
    revision: u64,
    row: i64,
    kind: StoredKind,
}

impl ValueRef {
    pub(super) fn load<T: serde::de::DeserializeOwned>(
        &self,
        tx: &rusqlite::Transaction<'_>,
    ) -> Result<T> {
        let sql = format!(
            "SELECT {} FROM {} WHERE rowid=?1",
            self.kind.column(),
            self.kind.table()
        );
        let body: String = tx
            .prepare_cached(&sql)?
            .query_row([self.row], |row| row.get(0))?;
        Ok(serde_json::from_str(&body)?)
    }

    pub(crate) fn record(
        binding: &project::ProjectBinding,
        run: &str,
        source: &str,
        id: &str,
        bytes: usize,
        revision: u64,
        row: i64,
    ) -> Self {
        Self {
            binding: binding.clone(),
            project: binding.project_id().into(),
            run: run.into(),
            source: Some(source.into()),
            id: id.into(),
            bytes,
            revision,
            row,
            kind: StoredKind::Record,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ValueChunk {
    pub bytes: Vec<u8>,
    pub next_offset: Option<usize>,
}

impl Project {
    pub(super) fn stored_value(
        &self,
        kind: StoredKind,
        row: i64,
        scope: (&str, Option<String>),
        id: String,
        bytes: usize,
        revision: u64,
    ) -> ValueRef {
        ValueRef {
            binding: self.binding(),
            project: self.id().to_owned(),
            run: scope.0.to_owned(),
            source: scope.1,
            id,
            bytes,
            revision,
            row,
            kind,
        }
    }

    /// Resolve a citation without materializing its body. This also lets a
    /// caller reopen a large source definition after losing the catalog page.
    pub fn value_reference(
        &self,
        run: &Reference,
        source: &str,
        record: Option<&str>,
        view: u64,
    ) -> Result<ValueRef> {
        self.check_reference(run)?;
        let budget = QueryControl::default().budget()?;
        let mut connection = self.reader(&budget)?;
        let tx = connection.transaction()?;
        checked_view(&tx, Some(view))?;
        let (row, bytes) = if let Some(id) = record {
            tx.query_row(
                "SELECT seq,body_bytes FROM records
                 WHERE run=?1 AND source=?2 AND id=?3 AND revision<=?4",
                params![run.id, source, id, view],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        } else {
            tx.query_row(
                "SELECT rowid,length(CAST(definition AS BLOB)) FROM sources
                 WHERE run=?1 AND id=?2 AND created_revision<=?3",
                params![run.id, source, view],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        }
        .optional()?
        .ok_or_else(|| Error::NotFound("stored value".into()))?;
        let kind = if record.is_some() {
            StoredKind::Record
        } else {
            StoredKind::Source
        };
        Ok(self.stored_value(
            kind,
            row,
            (&run.id, Some(source.into())),
            record.unwrap_or(source).into(),
            bytes,
            view,
        ))
    }

    pub fn read_value(
        &self,
        value: &ValueRef,
        offset: usize,
        max_bytes: usize,
    ) -> Result<ValueChunk> {
        if value.project != self.id() || value.binding != self.binding() {
            return Err(Error::ForeignProject);
        }
        if max_bytes == 0 || max_bytes > 1024 * 1024 {
            return Err(Error::Limit("value chunk requires 1 byte..=1 mib".into()));
        }
        let budget = QueryControl::default().budget()?;
        let mut connection = self.reader(&budget)?;
        let transaction = connection.transaction()?;
        checked_view(&transaction, Some(value.revision))?;
        let sql = match value.kind {
            StoredKind::Record => "SELECT run,id,source,revision FROM records WHERE seq=?1",
            StoredKind::Context => "SELECT run,id,NULL,revision FROM contexts WHERE seq=?1",
            StoredKind::Relationship => {
                "SELECT run,id,NULL,revision FROM relationships WHERE seq=?1"
            }
            StoredKind::Investigation => {
                "SELECT '',id,NULL,created_revision FROM investigations WHERE rowid=?1"
            }
            StoredKind::Run => "SELECT id,id,NULL,created_revision FROM runs WHERE rowid=?1",
            StoredKind::Target => "SELECT run,id,NULL,created_revision FROM targets WHERE rowid=?1",
            StoredKind::Source => "SELECT run,id,id,created_revision FROM sources WHERE rowid=?1",
            StoredKind::SourceEvent => {
                "SELECT run,id,source,revision FROM source_events WHERE seq=?1"
            }
        };
        let (run, id, source, revision): (String, String, Option<String>, u64) = transaction
            .query_row(sql, [value.row], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .optional()?
            .ok_or_else(|| Error::NotFound("stored value".into()))?;
        if run != value.run || id != value.id || source != value.source || revision > value.revision
        {
            return Err(Error::Conflict(
                "value reference does not match retained evidence".into(),
            ));
        }
        let mut blob = transaction.blob_open(
            rusqlite::MAIN_DB,
            value.kind.table(),
            value.kind.column(),
            value.row,
            true,
        )?;
        let length = blob.len();
        if value.bytes != length || offset > length {
            return Err(Error::Invalid("value length or offset mismatch".into()));
        }
        let size = max_bytes.min(length - offset);
        let mut bytes = vec![0; size];
        blob.seek(SeekFrom::Start(offset as u64))?;
        blob.read_exact(&mut bytes)?;
        let next = offset + size;
        Ok(ValueChunk {
            bytes,
            next_offset: (next < length).then_some(next),
        })
    }
}
