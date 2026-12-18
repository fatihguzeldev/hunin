//! Project-scoped evidence and contributions.
mod conditions;
pub use conditions::validate_condition_key;
mod grant;
pub use grant::{Permission, WriteAccess};
mod input;
pub mod retrieval;
pub(crate) mod schema;
use crate::{
    control::CALLER,
    project::{self, Error, Project, Reference, Result},
};
pub use input::{MAX_ENVELOPE_BYTES, parse, parse_envelope};
use rusqlite::{Connection, OptionalExtension, Params, params};
use serde_json::{Value, json};

#[derive(Clone)]
pub struct Store {
    grant: Option<grant::Grant>,
    pub(crate) project: Project,
}

fn invalid(field: &str) -> Error {
    Error::Invalid(format!("knowledge {field}"))
}
fn unavailable() -> Error {
    Error::NotFound("knowledge reference unavailable".into())
}
fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().ok_or_else(|| invalid(k))
}
fn one(db: &Connection, sql: &str, args: impl Params) -> Result<Option<Value>> {
    let raw: Option<String> = db.query_row(sql, args, |r| r.get(0)).optional()?;
    raw.map(|s| Ok(serde_json::from_str(&s)?)).transpose()
}
fn many(db: &Connection, sql: &str, args: impl Params) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query(args)?;
    let mut items = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let raw: String = row.get(0)?;
        bytes += raw.len();
        if bytes > 4 * 1024 * 1024 || items.len() == 2048 {
            return Err(Error::Limit("narrow the knowledge history".into()));
        }
        items.push(serde_json::from_str(&raw)?);
    }
    Ok(items)
}
fn check_view(db: &Connection, view: u64) -> Result<()> {
    if view > project::revision(db)? {
        Err(unavailable())
    } else {
        Ok(())
    }
}
fn head(db: &Connection, key: &str, view: u64) -> Result<Option<Value>> {
    one(
        db,
        "SELECT e.body FROM knowledge_heads h JOIN knowledge_entries e ON e.id=h.entry WHERE h.key=? AND h.revision<=? ORDER BY h.revision DESC LIMIT 1",
        params![key, view],
    )
}
fn leaves(db: &Connection, id: &str, view: u64) -> Result<Vec<Value>> {
    let root: String = db
        .query_row(
            "SELECT root FROM knowledge_entries WHERE id=? AND revision<=?",
            params![id, view],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(unavailable)?;
    many(
        db,
        "SELECT e.body FROM knowledge_entries e WHERE e.root=?1 AND e.revision<=?2 AND NOT EXISTS(SELECT 1 FROM knowledge_edges l JOIN knowledge_entries s ON s.id=l.entry WHERE l.kind='entry' AND l.id=e.id AND l.role='replaces' AND s.revision<=?2) ORDER BY e.id",
        params![root, view],
    )
}

// Return the original payload. Mutable fields are visible only with a
// transition proving that they had already been published at this view.
pub(crate) fn resolve(db: &Connection, r: &Value) -> Result<Value> {
    let view = r["view"].as_u64().ok_or_else(|| invalid("view"))?;
    check_view(db, view)?;
    let id = string(r, "id")?;
    let run = || string(r, "run");
    let result = match string(r, "kind")? {
        "entry" => one(
            db,
            "SELECT body FROM knowledge_entries WHERE id=? AND revision<=?",
            params![id, view],
        ),
        "request" => one(
            db,
            "SELECT body FROM knowledge_controls WHERE caller=? AND id=? AND revision<=? ORDER BY revision DESC LIMIT 1",
            params![r["caller"].as_str().unwrap_or(CALLER), id, view],
        ),
        "investigation" => one(
            db,
            "SELECT json_object('id',id,'name',name,'metadata',json(metadata),'revision',nullif(created_revision,0)) FROM investigations WHERE id=? AND coalesce(nullif(created_revision,0),(SELECT migration FROM knowledge_meta))<=?",
            params![id, view],
        ),
        "run" => one(
            db,
            "SELECT json_object('id',id,'investigation',investigation,'conditions',json(conditions),'revision',nullif(created_revision,0),'created_at_ms',created_at_ms,'label',label) FROM runs WHERE id=? AND coalesce(nullif(created_revision,0),(SELECT migration FROM knowledge_meta))<=?",
            params![id, view],
        ),
        "target" => one(
            db,
            "SELECT json_object('id',id,'identity',json(identity),'owned',json(iif(owned,'true','false')),'revision',nullif(created_revision,0)) FROM targets WHERE run=? AND id=? AND coalesce(nullif(created_revision,0),(SELECT migration FROM knowledge_meta))<=?",
            params![run()?, id, view],
        ),
        "source" => one(
            db,
            "SELECT json_object('id',id,'definition',json(definition),'revision',nullif(created_revision,0),'closed',json(iif(cutoff<=?3,'true','false')),'cutoff',iif(cutoff<=?3,cutoff,NULL),'outcome',json(iif(cutoff<=?3,outcome,NULL))) FROM sources WHERE run=?1 AND id=?2 AND coalesce(nullif(created_revision,0),(SELECT migration FROM knowledge_meta))<=?3",
            params![run()?, id, view],
        ),
        "source_event" => one(
            db,
            "SELECT body FROM source_events WHERE run=? AND source=? AND kind=? AND id=? AND revision<=?",
            params![
                run()?,
                string(r, "source")?,
                string(r, "event_kind")?,
                id,
                view
            ],
        ),
        "record" => one(
            db,
            "SELECT body FROM records WHERE run=? AND source=? AND id=? AND revision<=?",
            params![run()?, string(r, "source")?, id, view],
        ),
        "context" => one(
            db,
            "SELECT body FROM contexts WHERE run=? AND id=? AND revision<=?",
            params![run()?, id, view],
        ),
        "relationship" => one(
            db,
            "SELECT body FROM relationships WHERE run=? AND id=? AND revision<=?",
            params![run()?, id, view],
        ),
        _ => Err(invalid("reference kind")),
    }?;
    result.ok_or_else(unavailable)
}

impl Store {
    /// Trusted host access to a selected project. Use a scoped writer and
    /// reader for calls on behalf of participants with restricted grants.
    pub fn new(project: Project) -> Self {
        Self {
            project,
            grant: None,
        }
    }
    pub fn project(&self) -> &Project {
        &self.project
    }
    fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.authorized()?;
        self.project.check_binding(&self.project.binding())?;
        self.project.with_connection(|db| {
            let tx = db.transaction()?;
            self.project.check_store(&tx)?;
            let output = f(&tx)?;
            self.authorized()?;
            Ok(output)
        })
    }
    pub fn resolve(&self, reference: &Value) -> Result<Value> {
        if let Some(project) = reference.get("project")
            && *project != json!(self.project.binding())
        {
            return Err(Error::ForeignProject);
        }
        self.authorize(reference)?;
        self.read(|db| resolve(db, reference))
    }
    pub fn entry(&self, id: &str, view: u64) -> Result<Value> {
        self.resolve(&json!({"kind":"entry","id":id,"view":view}))
    }
    pub fn head(&self, key: &str, view: u64) -> Result<Option<Value>> {
        self.read(|db| {
            check_view(db, view)?;
            head(db, key, view)
        })
    }
    pub fn leaves(&self, id: &str, view: u64) -> Result<Vec<Value>> {
        self.read(|db| {
            check_view(db, view)?;
            leaves(db, id, view)
        })
    }
    pub fn launch(&self, run: &Reference, view: u64) -> Result<Option<Value>> {
        self.project.check_reference(run)?;
        self.read(|db|{
        check_view(db,view)?;
        let mut launches=many(db,"SELECT body FROM knowledge_controls c WHERE json_extract(body,'$.run_id')=?1 AND revision<=?2 AND json_extract(body,'$.action')='launch' AND revision=(SELECT max(revision) FROM knowledge_controls WHERE caller=c.caller AND id=c.id AND revision<=?2) LIMIT 2",params![run.id,view])?;
        if launches.len()>1{return Err(Error::Conflict("multiple launches require an explicit request".into()))}
        let mut item=launches.pop();
        if let Some(ref mut v)=item{
            v["request"]=json!({"kind":"request","caller":v["caller"],"id":v["id"],"view":view});
        }
        Ok(item)
    })
    }
    pub fn snapshots(&self, run: &Reference, view: u64) -> Result<Vec<Value>> {
        self.project.check_reference(run)?;
        self.read(|db|{
        check_view(db,view)?;
        many(db,"SELECT e.body FROM knowledge_edges l JOIN knowledge_entries e ON l.entry=e.id WHERE l.kind='run' AND l.id=?1 AND e.kind='snapshot' AND e.revision<=?2 GROUP BY e.id ORDER BY e.revision,e.slot",params![run.id,view])
    })
    }
    pub fn corrections(&self, record: &Value, view: u64) -> Result<Vec<Value>> {
        self.resolve(record)?;
        self.read(|db|{
        check_view(db,view)?;
        many(db,"SELECT e.body FROM knowledge_edges l JOIN knowledge_entries e ON l.entry=e.id WHERE l.kind='record' AND l.role='corrects_record' AND l.run=? AND l.source=? AND l.id=? AND e.revision<=? ORDER BY e.revision,e.slot",params![string(record,"run")?,string(record,"source")?,string(record,"id")?,view])
    })
    }
}
mod entry;
mod write;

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

// Called only on a newly accepted launch. The head check and its observed
// preparation evidence share the run's transaction and cannot race retirement.
pub(crate) fn preparation(
    db: &Connection,
    project: &Project,
    run: &Reference,
    args: &Value,
    revision: u64,
) -> Result<()> {
    let Some(obj) = args.as_object() else {
        return Ok(());
    };
    let snapshot = if let Some(m) = obj.get("measurement") {
        let reference = &m["definition"];
        if reference["kind"] != "entry" || reference["view"].as_u64().is_none_or(|v| v >= revision)
        {
            return Err(invalid("definition reference"));
        }
        let selected = resolve(db, reference)?;
        let def = &selected["body"]["definition"];
        let current = head(db, string(def, "key")?, revision)?;
        if selected["kind"] != "capability"
            || selected["body"]["action"] != "register"
            || current.as_ref() != Some(&selected)
            || def["cases"].get(string(m, "case")?).is_none()
        {
            return Err(Error::Conflict(
                "measurement definition no longer active".into(),
            ));
        }
        if m["preparation"]["definition"] != *reference || m["preparation"]["case"] != m["case"] {
            return Err(invalid("preparation scope"));
        }
        &m["preparation"]
    } else if let Some(prep) = obj.get("preparation") {
        prep
    } else {
        return Ok(());
    };
    if snapshot["point"] != "preparation" || snapshot.get("run").is_some() {
        return Err(invalid("preparation point"));
    }
    let mut item = json!({"version":1,"kind":"snapshot","body":snapshot,"links":[],"selectors":[],"replaces":[],"withdrawn":false});
    item["body"]["run"] = json!({"kind":"run","id":run.id,"view":revision});
    entry::insert(db, &project.binding(), &mut item, revision, &[], true, true)
}

impl Store {
    pub fn corrected_records(&self, run: &str, source: &str, view: u64) -> Result<Vec<String>> {
        self.read(|db|{
            check_view(db,view)?;
            let mut stmt=db.prepare("SELECT DISTINCT l.id FROM knowledge_edges l JOIN knowledge_entries e ON e.id=l.entry WHERE l.kind='record' AND l.role='corrects_record' AND l.run=? AND l.source=? AND e.revision<=? LIMIT 257")?;
            let ids=stmt.query_map(params![run,source,view],|r|r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            if ids.len()>256{return Err(Error::Limit("correction set".into()))}
            Ok(ids)
        })
    }
}

/// Persist the execution boundary with terminal control. A preflight digest
/// cannot be promoted to an execution observation. A successful in-process
/// decoder, however, consumes exactly the retained bytes identified here.
pub(crate) fn execution(
    db: &Connection,
    project: &Project,
    launch: &crate::control::RequestOutcome,
    result: &Value,
    revision: u64,
) -> Result<()> {
    let args = &launch.arguments;
    if launch.action != "launch" || launch.request.caller != CALLER {
        return Ok(());
    }
    let m = &args["measurement"];
    let Some(prep) = m.get("preparation").or_else(|| args.get("preparation")) else {
        return Ok(());
    };
    let mut body = prep.clone();
    body["point"] = json!("execution");
    body["run"] = json!({"kind":"run","id":launch.run.id,"view":revision});
    let mut missing = std::collections::BTreeMap::from([("dependencies", "incomplete")]);
    let mut facts = vec![];
    for fact in prep["facts"].as_array().into_iter().flatten() {
        if fact["basis"] == "declared" && fact["key"] != "dependencies" {
            facts.push(fact.clone());
        } else if let Some(key) = fact["key"].as_str() {
            missing.entry(key).or_insert("unverified");
        }
    }
    if args["import"] == 1 && result["parser_success"] == true {
        let artifact = resolve(db, &result["artifact"])?;
        for (role, hash) in [
            ("driver", &result["sha256"]),
            ("input", &artifact["body"]["sha256"]),
        ] {
            missing.remove(role);
            facts.retain(|f| f["key"] != role);
            facts.push(json!({"key":role,"basis":"observed","value":{"sha256":hash},"source":{"method":"retained-decode/1","role":role}}));
        }
    }
    body["facts"] = json!(facts);
    body["missing"] = Value::Array(
        missing
            .into_iter()
            .map(|(key, reason)| json!({"key":key,"reason":reason}))
            .collect(),
    );
    let mut item = json!({"version":1,"kind":"snapshot","body":body,"links":[],"selectors":[],"replaces":[],"withdrawn":false});
    entry::insert(db, &project.binding(), &mut item, revision, &[], true, true)
}
