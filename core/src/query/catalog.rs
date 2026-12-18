use super::*;
use crate::control::RequestId;
use crate::records::SourceDefinition;
use rusqlite::{Row, Transaction};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum CatalogScope {
    Investigations,
    AllRuns,
    Runs { investigation: String },
    Run { run: String },
    Requests { run: String },
    Targets { run: String },
    Sources { run: String },
    Events { run: String, source: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogCursor {
    binding: project::ProjectBinding,
    scope: CatalogScope,
    revision: u64,
    after: i64,
}

impl CatalogCursor {
    /// starting at a pinned view bypasses live owner recovery.
    fn at(binding: project::ProjectBinding, scope: CatalogScope, revision: u64) -> Self {
        Self {
            binding,
            scope,
            revision,
            after: 0,
        }
    }
    pub fn sources(binding: project::ProjectBinding, run: String, view: u64) -> Self {
        Self::at(binding, CatalogScope::Sources { run }, view)
    }
    pub fn targets(binding: project::ProjectBinding, run: String, view: u64) -> Self {
        Self::at(binding, CatalogScope::Targets { run }, view)
    }
    pub fn events(
        binding: project::ProjectBinding,
        run: String,
        source: String,
        view: u64,
    ) -> Self {
        Self::at(binding, CatalogScope::Events { run, source }, view)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogPage<T> {
    pub revision: u64,
    pub items: Vec<T>,
    pub continuation: Option<CatalogCursor>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredValue<T> {
    pub value: Option<T>,
    pub reference: ValueRef,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InvestigationInfo {
    pub reference: Reference,
    pub name: String,
    pub metadata: StoredValue<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunInfo {
    pub reference: Reference,
    pub investigation: Reference,
    pub label: Option<String>,
    pub created_at_ms: Option<i64>,
    pub created_revision: Option<u64>,
    pub conditions: StoredValue<Value>,
}

/// immutable request identity at the catalog revision. use
/// [`Controller::lookup`](crate::control::Controller::lookup) for live status.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RequestInfo {
    pub request: RequestId,
    pub run: Reference,
    pub action: String,
    pub created_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TargetInfo {
    pub reference: project::TargetRef,
    pub identity: StoredValue<Value>,
    pub owned: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceInfo {
    pub run: Reference,
    pub id: String,
    pub ready: bool,
    pub closed: bool,
    pub cutoff: Option<u64>,
    pub gap_count: u64,
    pub definition: StoredValue<SourceDefinition>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceEventInfo {
    pub run: Reference,
    pub source: String,
    pub id: String,
    pub kind: String,
    pub revision: u64,
    pub metadata: StoredValue<Value>,
}

impl Project {
    pub fn investigations(
        &self,
        limits: QueryLimits,
        cursor: Option<&CatalogCursor>,
    ) -> Result<CatalogPage<InvestigationInfo>> {
        self.catalog(
            CatalogScope::Investigations,
            limits,
            cursor,
            "SELECT rowid,id,name,length(CAST(metadata AS BLOB)) FROM investigations
             WHERE created_revision<=?1 AND rowid>?2 ORDER BY rowid LIMIT ?3",
            Vec::new(),
            |tx, row, revision, remaining| {
                let id: String = row.get(1)?;
                let item = InvestigationInfo {
                    reference: self.reference(&id),
                    name: row.get(2)?,
                    metadata: StoredValue {
                        value: None,
                        reference: self.stored_value(
                            StoredKind::Investigation,
                            row.get(0)?,
                            ("", None),
                            id,
                            row.get(3)?,
                            revision,
                        ),
                    },
                };
                inline_value(tx, item, remaining, |item| &mut item.metadata)
            },
        )
    }

    pub fn runs(
        &self,
        investigation: &Reference,
        limits: QueryLimits,
        cursor: Option<&CatalogCursor>,
    ) -> Result<CatalogPage<RunInfo>> {
        self.check_reference(investigation)?;
        self.run_catalog(
            CatalogScope::Runs {
                investigation: investigation.id.clone(),
            },
            limits,
            cursor,
            "AND investigation=?4",
            vec![SqlValue::Text(investigation.id.clone())],
        )
    }

    /// includes unfinished runs and runs created without a launch.
    pub fn all_runs(
        &self,
        limits: QueryLimits,
        cursor: Option<&CatalogCursor>,
    ) -> Result<CatalogPage<RunInfo>> {
        self.run_catalog(CatalogScope::AllRuns, limits, cursor, "", Vec::new())
    }

    pub fn run(&self, run: &Reference, limits: QueryLimits) -> Result<RunInfo> {
        self.check_reference(run)?;
        self.run_catalog(
            CatalogScope::Run {
                run: run.id.clone(),
            },
            limits,
            None,
            "AND id=?4",
            vec![SqlValue::Text(run.id.clone())],
        )?
        .items
        .pop()
        .ok_or_else(|| Error::NotFound(format!("run {}", run.id)))
    }

    fn run_catalog(
        &self,
        scope: CatalogScope,
        limits: QueryLimits,
        cursor: Option<&CatalogCursor>,
        predicate: &str,
        extra: Vec<SqlValue>,
    ) -> Result<CatalogPage<RunInfo>> {
        let sql = format!(
            "SELECT rowid,id,investigation,label,created_at_ms,NULLIF(created_revision,0),
                    length(CAST(conditions AS BLOB))
             FROM runs WHERE created_revision<=?1 AND rowid>?2 {predicate}
             ORDER BY rowid LIMIT ?3"
        );
        self.catalog(
            scope,
            limits,
            cursor,
            &sql,
            extra,
            |transaction, row, revision, remaining| {
                let seq = row.get(0)?;
                let id: String = row.get(1)?;
                let bytes = row.get(6)?;
                let item = RunInfo {
                    reference: self.reference(&id),
                    investigation: self.reference(&row.get::<_, String>(2)?),
                    label: row.get(3)?,
                    created_at_ms: row.get(4)?,
                    created_revision: row.get(5)?,
                    conditions: StoredValue {
                        value: None,
                        reference: self.stored_value(
                            StoredKind::Run,
                            seq,
                            (&id, None),
                            id.clone(),
                            bytes,
                            revision,
                        ),
                    },
                };
                inline_value(transaction, item, remaining, |item| &mut item.conditions)
            },
        )
    }

    /// enumerate all controls for a run, including multiple legacy launches.
    /// the catalog omits mutable outcomes and potentially large launch arguments.
    pub fn requests(
        &self,
        run: &Reference,
        limits: QueryLimits,
        cursor: Option<&CatalogCursor>,
    ) -> Result<CatalogPage<RequestInfo>> {
        self.check_reference(run)?;
        self.catalog(
            CatalogScope::Requests {
                run: run.id.clone(),
            },
            limits,
            cursor,
            "SELECT rowid,caller,id,action,NULLIF(created_revision,0)
             FROM control_requests WHERE created_revision<=?1 AND rowid>?2 AND run_id=?4
             ORDER BY rowid LIMIT ?3",
            vec![SqlValue::Text(run.id.clone())],
            |_, row, _, _| {
                Ok(RequestInfo {
                    request: RequestId {
                        project: self.id().to_owned(),
                        caller: row.get(1)?,
                        id: row.get(2)?,
                    },
                    run: run.clone(),
                    action: row.get(3)?,
                    created_revision: row.get(4)?,
                })
            },
        )
    }

    /// list registered instances even if collection failed before source registration.
    pub fn targets(
        &self,
        run: &Reference,
        limits: QueryLimits,
        cursor: Option<&CatalogCursor>,
    ) -> Result<CatalogPage<TargetInfo>> {
        self.check_reference(run)?;
        self.catalog(
            CatalogScope::Targets {
                run: run.id.clone(),
            },
            limits,
            cursor,
            "SELECT rowid,id,owned,length(CAST(identity AS BLOB))
             FROM targets WHERE created_revision<=?1 AND rowid>?2 AND run=?4
             ORDER BY rowid LIMIT ?3",
            vec![SqlValue::Text(run.id.clone())],
            |tx, row, view, remaining| {
                let seq = row.get(0)?;
                let id: String = row.get(1)?;
                let bytes = row.get(3)?;
                let item = TargetInfo {
                    reference: project::TargetRef {
                        project: self.id().into(),
                        run: run.id.clone(),
                        id: id.clone(),
                    },
                    owned: row.get(2)?,
                    identity: StoredValue {
                        value: None,
                        reference: self.stored_value(
                            StoredKind::Target,
                            seq,
                            (&run.id, None),
                            id,
                            bytes,
                            view,
                        ),
                    },
                };
                inline_value(tx, item, remaining, |item| &mut item.identity)
            },
        )
    }

    pub fn sources(
        &self,
        run: &Reference,
        limits: QueryLimits,
        cursor: Option<&CatalogCursor>,
    ) -> Result<CatalogPage<SourceInfo>> {
        self.check_reference(run)?;
        if cursor.is_none() {
            self.recover_interrupted()?;
        }
        self.catalog(
            CatalogScope::Sources {
                run: run.id.clone(),
            },
            limits,
            cursor,
            "SELECT s.rowid,s.id,length(CAST(s.definition AS BLOB)),s.closed AND s.cutoff<=?1,
                    CASE WHEN s.cutoff<=?1 THEN s.cutoff END,
                    EXISTS(SELECT 1 FROM source_events e WHERE e.run=s.run AND e.source=s.id
                           AND e.kind='ready' AND e.revision<=?1),
                    (SELECT count(*) FROM source_events e WHERE e.run=s.run AND e.source=s.id
                           AND e.kind='gap' AND e.revision<=?1)
             FROM sources s WHERE s.created_revision<=?1 AND s.rowid>?2 AND s.run=?4
             ORDER BY s.rowid LIMIT ?3",
            vec![SqlValue::Text(run.id.clone())],
            |tx, row, revision, remaining| {
                let id: String = row.get(1)?;
                let item = SourceInfo {
                    run: run.clone(),
                    id: id.clone(),
                    closed: row.get(3)?,
                    cutoff: row.get(4)?,
                    ready: row.get(5)?,
                    gap_count: row.get(6)?,
                    definition: StoredValue {
                        value: None,
                        reference: self.stored_value(
                            StoredKind::Source,
                            row.get(0)?,
                            (&run.id, Some(id.clone())),
                            id,
                            row.get(2)?,
                            revision,
                        ),
                    },
                };
                inline_value(tx, item, remaining, |item| &mut item.definition)
            },
        )
    }

    pub fn source_events(
        &self,
        run: &Reference,
        source: &str,
        limits: QueryLimits,
        cursor: Option<&CatalogCursor>,
    ) -> Result<CatalogPage<SourceEventInfo>> {
        self.check_reference(run)?;
        project::validate_id(source)?;
        self.catalog(
            CatalogScope::Events {
                run: run.id.clone(),
                source: source.to_owned(),
            },
            limits,
            cursor,
            "SELECT seq,id,kind,revision,length(CAST(body AS BLOB)) FROM source_events
             WHERE revision<=?1 AND seq>?2 AND run=?4 AND source=?5 ORDER BY seq LIMIT ?3",
            vec![
                SqlValue::Text(run.id.clone()),
                SqlValue::Text(source.to_owned()),
            ],
            |tx, row, revision, remaining| {
                let id: String = row.get(1)?;
                let item = SourceEventInfo {
                    run: run.clone(),
                    source: source.to_owned(),
                    id: id.clone(),
                    kind: row.get(2)?,
                    revision: row.get(3)?,
                    metadata: StoredValue {
                        value: None,
                        reference: self.stored_value(
                            StoredKind::SourceEvent,
                            row.get(0)?,
                            (&run.id, Some(source.to_owned())),
                            id,
                            row.get(4)?,
                            revision,
                        ),
                    },
                };
                inline_value(tx, item, remaining, |item| &mut item.metadata)
            },
        )
    }

    fn catalog<T: Serialize>(
        &self,
        scope: CatalogScope,
        limits: QueryLimits,
        cursor: Option<&CatalogCursor>,
        sql: &str,
        extra: Vec<SqlValue>,
        mut decode: impl FnMut(&Transaction<'_>, &Row<'_>, u64, usize) -> Result<T>,
    ) -> Result<CatalogPage<T>> {
        limits.validate()?;
        if let Some(cursor) = cursor {
            if cursor.binding != self.binding() {
                return Err(Error::ForeignProject);
            }
            if cursor.scope != scope || cursor.after < 0 {
                return Err(Error::Conflict(
                    "catalog continuation belongs to another scope".into(),
                ));
            }
        }
        let budget = QueryControl::default().budget()?;
        (|| {
            let mut connection = self.reader(&budget)?;
            let transaction = connection.transaction()?;
            match &scope {
                CatalogScope::Investigations | CatalogScope::AllRuns | CatalogScope::Run { .. } => {
                }
                CatalogScope::Runs { investigation } => {
                    project::require_investigation(&transaction, investigation)?
                }
                CatalogScope::Targets { run }
                | CatalogScope::Sources { run }
                | CatalogScope::Requests { run } => project::require_run(&transaction, run)?,
                CatalogScope::Events { run, source } => {
                    if transaction
                        .query_row(
                            "SELECT 1 FROM sources WHERE run=?1 AND id=?2",
                            params![run, source],
                            |_| Ok(()),
                        )
                        .optional()?
                        .is_none()
                    {
                        return Err(Error::NotFound(format!("source {source}")));
                    }
                }
            }
            let revision = checked_view(&transaction, cursor.map(|cursor| cursor.revision))?;
            let mut after = cursor.map_or(0, |cursor| cursor.after);
            let token = CatalogCursor {
                binding: self.binding(),
                scope,
                revision,
                after: i64::MAX,
            };
            let mut page = CatalogPage {
                revision,
                items: Vec::new(),
                continuation: Some(token.clone()),
            };
            let mut used = encoded_size(&page)?;
            if used > limits.max_bytes {
                return Err(Error::Limit(
                    "catalog continuation exceeds page budget".into(),
                ));
            }
            let mut args = vec![
                SqlValue::Integer(as_i64(revision)?),
                SqlValue::Integer(after),
                SqlValue::Integer((limits.max_rows + 1) as i64),
            ];
            args.extend(extra);
            let mut statement = transaction.prepare(sql)?;
            let mut rows = statement.query(params_from_iter(args))?;
            let mut more = false;
            while let Some(row) = rows.next()? {
                budget.check()?;
                if page.items.len() == limits.max_rows {
                    more = true;
                    break;
                }
                let item = decode(
                    &transaction,
                    row,
                    revision,
                    limits.max_bytes.saturating_sub(used + 1),
                )?;
                let cost = encoded_size(&item)? + 1;
                if used + cost > limits.max_bytes {
                    if page.items.is_empty() {
                        return Err(Error::Limit("catalog reference exceeds page budget".into()));
                    }
                    more = true;
                    break;
                }
                used += cost;
                after = row.get(0)?;
                page.items.push(item);
            }
            page.continuation = more.then_some(CatalogCursor { after, ..token });
            if encoded_size(&page)? > limits.max_bytes {
                return Err(Error::Limit("catalog result exceeds page budget".into()));
            }
            Ok(page)
        })()
        .map_err(query_error)
    }
}

fn inline_value<T: Serialize, V: serde::de::DeserializeOwned>(
    tx: &Transaction<'_>,
    mut item: T,
    remaining: usize,
    field: impl Fn(&mut T) -> &mut StoredValue<V>,
) -> Result<T> {
    if encoded_size(&item)? + field(&mut item).reference.bytes <= remaining {
        let stored = field(&mut item);
        stored.value = Some(stored.reference.load(tx)?);
        if encoded_size(&item)? > remaining {
            field(&mut item).value = None;
        }
    }
    Ok(item)
}
