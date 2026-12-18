use super::*;
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeMap;

impl Project {
    pub fn delivery(&self, run: &Reference, source: &str, id: &str, view: u64) -> Result<Value> {
        self.check_reference(run)?;
        self.with_connection(|db|{
            if view>crate::project::revision(db)? {return Err(Error::Invalid("future view".into()));}
            db.query_row("SELECT record_count,revision FROM delivery_batches WHERE run=?1 AND source=?2 AND id=?3 AND revision<=?4",
                params![run.id,source,id,view],|r|Ok(json!({"run":run.id,"source":source,"delivery":id,"records":r.get::<_,u64>(0)?,"revision":r.get::<_,u64>(1)?})))
            .optional()?.ok_or_else(||Error::NotFound("delivery at view".into()))
        })
    }

    pub fn custom_coverage(&self, run: &Reference, source: &str, view: u64) -> Result<Value> {
        self.check_reference(run)?;
        self.with_connection(|db| {
            if view>crate::project::revision(db)? {return Err(Error::Invalid("future view".into()));}
            let (definition,outcome):(String,Option<String>)=db.query_row(
                "SELECT definition,CASE WHEN cutoff<=?3 THEN outcome END FROM sources WHERE run=?1 AND id=?2 AND created_revision<=?3",
                params![run.id,source,view],|r|Ok((r.get(0)?,r.get(1)?))).optional()?.ok_or_else(||Error::NotFound("source at view".into()))?;
            let outcome:Option<Value>=outcome.as_deref().map(serde_json::from_str).transpose()?;
            coverage(db,&run.id,&serde_json::from_str(&definition)?,view,outcome.as_ref())
        })
    }
}

fn coverage(
    db: &Connection,
    run: &str,
    definition: &SourceDefinition,
    view: u64,
    outcome: Option<&Value>,
) -> Result<Value> {
    let schemas = definition.custom_schemas()?;
    let mut result = json!({});
    if schemas.is_empty() {
        return Ok(result);
    }
    let source = &definition.id;
    let ready:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM source_events WHERE run=?1 AND source=?2 AND kind='ready' AND revision<=?3)",params![run,source,view],|r|r.get(0))?;
    let mut counts = BTreeMap::new();
    let mut rows=db.prepare("SELECT schema_name,count(*) FROM records WHERE run=?1 AND source=?2 AND revision<=?3 GROUP BY schema_name")?;
    for row in rows.query_map(params![run, source, view], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?))
    })? {
        let (key, n) = row?;
        counts.insert(key, n);
    }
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
    let body = outcome.unwrap_or(&Value::Null);
    let external = body.get("schemas").is_some();
    let statuses = if external {
        &body["schemas"]
    } else {
        &body["custom"]["status"]
    };
    let delivery = body["custom"]["delivery"].as_str();
    let delivered:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM delivery_batches WHERE run=?1 AND source=?2 AND revision<=?3 AND (?4 OR id=?5))",params![run,source,view,external,delivery],|r|r.get(0))?;
    for (name, c) in schemas.iter() {
        let n = counts.get(name).copied().unwrap_or_default();
        let losses = gaps.get(name).copied().unwrap_or_default() + unknown;
        let status = &statuses[name];
        let reason = if !ready {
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
        result[name] = json!({"version":1,"digest":c.digest,"many":c.many(),"retained":n,"dropped":status["dropped"],"gaps":losses,"complete":reason.is_none(),"reason":reason});
    }
    Ok(result)
}

pub(super) fn validate_close(
    db: &Connection,
    run: &str,
    source: &str,
    outcome: &Value,
) -> Result<()> {
    let def: String = db.query_row(
        "SELECT definition FROM sources WHERE run=?1 AND id=?2",
        params![run, source],
        |r| r.get(0),
    )?;
    let def: SourceDefinition = serde_json::from_str(&def)?;
    if def.metadata.get("hunin_custom_schemas").is_none() {
        return Ok(());
    }
    let actual = coverage(db, run, &def, crate::project::revision(db)?, Some(outcome))?;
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
