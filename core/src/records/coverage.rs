use std::collections::BTreeMap;

use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::{CustomSchemas, SourceStatus};
use crate::project::{self, Error, Project, Reference, Result};

impl Project {
    pub fn custom_coverage(&self, run: &Reference, source: &str, view: u64) -> Result<Value> {
        self.check_reference(run)?;
        self.with_connection(|db| {
            if view > project::revision(db)? {
                return Err(Error::Invalid("future view".into()));
            }
            let status = SourceStatus::read(db, &run.id, source, Some(view))?;
            coverage(db, &run.id, &status, view, status.outcome.as_ref())
        })
    }
}

const COUNT_INPUT: &str = "SELECT schema_name FROM records INDEXED BY records_source
     WHERE run=?1 AND source=?2 AND revision<=?3";

fn schema_counts(
    db: &Connection,
    run: &str,
    source: &str,
    view: u64,
) -> Result<BTreeMap<String, u64>> {
    // project connections keep temporary tables in memory. grouping an
    // unindexed schema column in sqlite sorts every row before producing a
    // count. retain one counter per declared schema instead.
    let mut counts = BTreeMap::<String, u64>::new();
    let mut statement = db.prepare(COUNT_INPUT)?;
    let mut rows = statement.query(params![run, source, view])?;
    while let Some(row) = rows.next()? {
        let name = row
            .get_ref(0)?
            .as_str()
            .map_err(|_| Error::Invalid("invalid stored schema".into()))?;
        if let Some(n) = counts.get_mut(name) {
            *n += 1;
        } else {
            counts.insert(name.to_owned(), 1);
        }
    }
    Ok(counts)
}

fn schema_gaps(
    db: &Connection,
    run: &str,
    source: &str,
    view: u64,
    schemas: &CustomSchemas,
) -> Result<(BTreeMap<String, u64>, u64)> {
    let mut gaps = BTreeMap::<String, u64>::new();
    let mut unknown = 0;
    let mut events = db.prepare(
        "SELECT body FROM source_events WHERE run=?1 AND source=?2 AND kind='gap' AND revision<=?3",
    )?;
    for row in events.query_map(params![run, source, view], |r| r.get::<_, String>(0))? {
        let gap: Value = serde_json::from_str(&row?)?;
        if let Some(names) = gap["schemas"].as_array().filter(|a| {
            !a.is_empty()
                && a.iter()
                    .all(|n| n.as_str().and_then(|n| schemas.get(n)).is_some())
        }) {
            for name in names {
                *gaps.entry(name.as_str().unwrap().to_owned()).or_default() += 1;
            }
        } else {
            unknown += 1;
        }
    }
    Ok((gaps, unknown))
}

fn coverage(
    db: &Connection,
    run: &str,
    state: &SourceStatus,
    view: u64,
    outcome: Option<&Value>,
) -> Result<Value> {
    let schemas = state.definition.custom_schemas()?;
    let mut result = json!({});
    if schemas.is_empty() {
        return Ok(result);
    }
    let source = &state.definition.id;
    let counts = schema_counts(db, run, source, view)?;
    let (gaps, unknown) = if state.gap_count == 0 {
        (BTreeMap::new(), 0)
    } else {
        schema_gaps(db, run, source, view, &schemas)?
    };
    let body = outcome.unwrap_or(&Value::Null);
    let external = body.get("schemas").is_some();
    let statuses = if external {
        &body["schemas"]
    } else {
        &body["custom"]["status"]
    };
    let delivery = body["custom"]["delivery"].as_str();
    let delivered: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_batches
                       WHERE run=?1 AND source=?2 AND revision<=?3 AND (?4 OR id=?5))",
        params![run, source, view, external, delivery],
        |row| row.get(0),
    )?;
    for (name, c) in schemas.iter() {
        let n = counts.get(name).copied().unwrap_or_default();
        let losses = gaps.get(name).copied().unwrap_or_default() + unknown;
        let status = &statuses[name];
        let reason = if !state.ready {
            Some("not ready")
        } else if outcome.is_none() {
            Some("no cutoff")
        } else if !status.is_object() {
            Some("missing status")
        } else if !c.many() && n != 1 {
            Some("missing singleton")
        } else if !delivered && !(external && c.many() && n == 0) {
            Some("missing delivery")
        } else if status["retained"] != n {
            Some("retained count mismatch")
        } else if losses > 0 {
            Some("gap")
        } else if status["dropped"] != 0 {
            Some("drops or missing drop count")
        } else if status["complete"] != true || body["outcome"] == "failed" {
            Some("incomplete")
        } else {
            None
        };
        result[name] = json!({
            "version": 1,
            "digest": c.digest,
            "many": c.many(),
            "retained": n,
            "dropped": status["dropped"],
            "gaps": losses,
            "complete": reason.is_none(),
            "reason": reason
        });
    }
    Ok(result)
}

pub(super) fn validate_close(
    db: &Connection,
    run: &str,
    source: &str,
    outcome: &Value,
) -> Result<()> {
    let view = project::revision(db)?;
    let state = SourceStatus::read(db, run, source, Some(view))?;
    if state
        .definition
        .metadata
        .get("hunin_custom_schemas")
        .is_none()
    {
        return Ok(());
    }
    let actual = coverage(db, run, &state, view, Some(outcome))?;
    let statuses = outcome["schemas"]
        .as_object()
        .ok_or_else(|| Error::Invalid("missing statuses".into()))?;
    if actual.as_object().unwrap().len() != statuses.len() {
        return Err(Error::Invalid("status count".into()));
    }
    for (name, status) in statuses {
        let current = &actual[name];
        if current.is_null()
            || !status.as_object().is_some_and(|m| m.len() == 3)
            || !status["retained"].is_u64()
            || status["retained"] != current["retained"]
            || !status["dropped"].is_u64()
            || !status["complete"].is_boolean()
            || (status["complete"] == true && current["complete"] != true)
            || (outcome["outcome"] == "complete" && current["complete"] != true)
        {
            return Err(Error::Invalid(format!(
                "inconsistent close status for {name}"
            )));
        }
    }
    Ok(())
}

#[test]
fn profile_counts_visit_only_the_pinned_source_without_a_temporary_sort() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "demo").unwrap();
    p.with_connection(|db| {
        let mut plan = db.prepare(&format!("explain query plan {COUNT_INPUT}"))?;
        let steps = plan
            .query_map(params!["r", "s", 1], |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(
            steps.iter().any(|step| step.contains("records_source")),
            "{steps:?}"
        );
        assert!(
            steps.iter().all(|step| !step.contains("TEMP B-TREE")),
            "{steps:?}"
        );
        Ok(())
    })
    .unwrap();
}
