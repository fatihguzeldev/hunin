use rusqlite::{Connection, params, types::Value as SqlValue};

use super::{Query, QueryBudget, QueryLimits};
use crate::project::{self, Error, Result};
use crate::records::RecordSchema;

pub(super) struct Filters {
    pub sql: String,
    pub arguments: Vec<SqlValue>,
}

pub(super) fn compile(query: &Query, version: Option<u32>, limits: QueryLimits) -> Result<Filters> {
    if query.fields.len() > 16 {
        return Err(Error::Limit("query exceeds 16 field filters".into()));
    }
    let mut fields = Vec::with_capacity(query.fields.len());
    for field in &query.fields {
        project::validate_id(&field.name)?;
        let value = project::encode_bounded(&field.value)?;
        if value.len() > 4096 {
            return Err(Error::Limit("field filter exceeds 4 kib".into()));
        }
        fields.push(value);
    }

    // The first three parameters are the scan bounds and snapshot revision.
    // All field predicates reuse the same record window and run.
    let mut sql = String::from(
        "SELECT r.seq,r.source,r.id,r.body_bytes FROM records r
         WHERE r.seq>?1 AND r.seq<=?2 AND r.revision<=?3 AND r.run=?4",
    );
    let mut arguments = vec![SqlValue::Text(query.run.id.clone())];
    for (column, value) in [
        ("source", &query.source),
        ("schema_name", &query.schema),
        ("subject", &query.subject),
        ("function", &query.function),
        ("location", &query.location),
        ("operation", &query.operation),
    ] {
        if let Some(value) = value {
            if value.len() > 4096 {
                return Err(Error::Limit("query dimension exceeds 4 kib".into()));
            }
            sql.push_str(&format!(" AND r.{column}=?"));
            arguments.push(SqlValue::Text(value.clone()));
        }
    }
    if let Some(version) = version {
        sql.push_str(" AND r.schema_version=?");
        arguments.push(SqlValue::Integer(version.into()));
    }
    if let Some(time) = &query.time {
        project::validate_id(&time.clock)?;
        if time.end < time.start {
            return Err(Error::Invalid("query interval is reversed".into()));
        }
        sql.push_str(" AND r.clock=? AND r.start<=? AND coalesce(r.end,r.start)>=?");
        arguments.extend([
            SqlValue::Text(time.clock.clone()),
            SqlValue::Integer(time.end),
            SqlValue::Integer(time.start),
        ]);
    }
    for (field, value) in query.fields.iter().zip(fields) {
        sql.push_str(
            " AND r.seq IN (
                SELECT record FROM record_fields WHERE name=? AND value=?
                AND record IN (SELECT seq FROM records WHERE run=?4 AND seq>?1 AND seq<=?2)
            )",
        );
        arguments.extend([SqlValue::Text(field.name.clone()), SqlValue::Text(value)]);
    }
    sql.push_str(" ORDER BY r.seq LIMIT ?");
    arguments.push(SqlValue::Integer((limits.max_rows + 1) as i64));
    Ok(Filters { sql, arguments })
}

pub(super) fn check_scope(
    connection: &Connection,
    query: &Query,
    revision: u64,
    version: Option<u32>,
    budget: &QueryBudget,
) -> Result<()> {
    validate_field_filters(connection, query, revision, version, budget)?;
    validate_time_scope(connection, query, revision, budget)
}

fn validate_field_filters(
    connection: &Connection,
    query: &Query,
    revision: u64,
    version: Option<u32>,
    budget: &QueryBudget,
) -> Result<()> {
    if query.fields.is_empty() {
        return Ok(());
    }
    let mut found = vec![false; query.fields.len()];
    let mut statement = connection.prepare(
        "SELECT ss.body FROM source_schemas ss
         JOIN sources s ON s.run=ss.run AND s.id=ss.source
         WHERE ss.run=?1 AND (?2 IS NULL OR ss.source=?2) AND (?3 IS NULL OR ss.name=?3)
           AND s.created_revision<=?4 AND (?5 IS NULL OR ss.version=?5)",
    )?;
    let mut rows = statement.query(params![
        query.run.id,
        query.source,
        query.schema,
        revision,
        version
    ])?;
    while let Some(row) = rows.next()? {
        budget.check()?;
        let schema: RecordSchema = serde_json::from_str(&row.get::<_, String>(0)?)?;
        for (index, filter) in query.fields.iter().enumerate() {
            if schema.fields.get(&filter.name).is_some_and(|field| {
                field.kind.supports_equality() && field.kind.accepts(&filter.value)
            }) {
                found[index] = true;
            }
        }
        if found.iter().all(|found| *found) {
            return Ok(());
        }
    }
    let missing = query
        .fields
        .iter()
        .zip(found)
        .filter_map(|(field, found)| (!found).then_some(field.name.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    Err(Error::Invalid(format!(
        "unsupported scalar field predicate for selected source schemas: {missing}"
    )))
}

fn validate_time_scope(
    connection: &Connection,
    query: &Query,
    revision: u64,
    budget: &QueryBudget,
) -> Result<()> {
    let Some(time) = &query.time else {
        return Ok(());
    };
    let mut statement = connection.prepare(
        "SELECT s.definition FROM sources s
         WHERE s.run=?1 AND s.created_revision<=?2 AND (?3 IS NULL OR s.id=?3)
           AND (?4 IS NULL OR EXISTS(
               SELECT 1 FROM source_schemas ss
               WHERE ss.run=s.run AND ss.source=s.id AND ss.name=?4
           ))",
    )?;
    let mut rows = statement.query(params![query.run.id, revision, query.source, query.schema])?;
    let mut found = false;
    while let Some(row) = rows.next()? {
        budget.check()?;
        let definition: crate::records::SourceDefinition =
            serde_json::from_str(&row.get::<_, String>(0)?)?;
        if definition.clocks.iter().any(|clock| clock.id == time.clock) {
            if found {
                return Err(Error::Invalid(
                    "time predicate matches multiple source-local clocks; select one source".into(),
                ));
            }
            found = true;
        }
    }
    if !found {
        return Err(Error::Invalid(
            "time predicate names no registered clock in the selected source schemas".into(),
        ));
    }
    Ok(())
}
