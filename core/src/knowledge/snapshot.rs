//! Evidence collected at admission and completion belongs to the control transaction.
use super::{entry, head, invalid, resolve, string};
use crate::{
    control::{CALLER, RequestOutcome},
    project::{Error, Project, Reference, Result},
};
use rusqlite::Connection;
use serde_json::{Value, json};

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
    insert(db, project, run, revision, snapshot.clone())
}

/// Persist the execution boundary with terminal control. A preflight digest
/// cannot be promoted to an execution observation. A successful in-process
/// decoder, however, consumes exactly the retained bytes identified here.
pub(crate) fn execution(
    db: &Connection,
    project: &Project,
    launch: &RequestOutcome,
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
    let mut missing = std::collections::BTreeMap::from([("dependencies", "incomplete")]);
    let mut facts = Vec::new();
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
            facts.push(json!({
                "key": role,
                "basis": "observed",
                "value": {"sha256":hash},
                "source": {"method":"retained-decode/1","role":role}
            }));
        }
    }
    let mut body = prep.clone();
    body["point"] = json!("execution");
    body["facts"] = Value::Array(facts);
    body["missing"] = Value::Array(
        missing
            .into_iter()
            .map(|(key, reason)| json!({"key":key,"reason":reason}))
            .collect(),
    );
    insert(db, project, &launch.run, revision, body)
}

fn insert(
    db: &Connection,
    project: &Project,
    run: &Reference,
    revision: u64,
    mut body: Value,
) -> Result<()> {
    body["run"] = json!({"kind":"run","id":run.id,"view":revision});
    let mut item = json!({
        "version": 1,
        "kind": "snapshot",
        "links": [],
        "selectors": [],
        "replaces": [],
        "withdrawn": false
    });
    item["body"] = body;
    entry::insert(
        db,
        &project.binding(),
        &mut item,
        revision,
        &[],
        entry::Publication::ControlSnapshot,
    )
}
