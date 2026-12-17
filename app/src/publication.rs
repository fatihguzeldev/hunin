//! Independent producers. The host grants the action and supplies the producer identity.
use hunin_core::{
    knowledge::Store,
    project::{Error, Project, Reference, Result, TargetRef},
    query::{Context, Origin, RecordRef, Relationship},
    records::{Clock, CustomSchemas, Record, SourceDefinition},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn invalid(field: &str) -> Error {
    Error::Invalid(format!("invalid publication {field}"))
}

fn fields(v: &Value, required: &str, optional: &str) -> Result<()> {
    let map = v.as_object().ok_or_else(|| invalid("object"))?;
    if let Some(k) = required.split_whitespace().find(|k| !map.contains_key(*k)) {
        return Err(invalid(k));
    }
    for k in map.keys() {
        if !required
            .split_whitespace()
            .chain(optional.split_whitespace())
            .any(|s| s == k)
        {
            return Err(invalid(k));
        }
    }
    Ok(())
}

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(key))
}
fn id<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    let s = text(v, key)?;
    if s.len() > 256 || s.contains(char::is_control) {
        return Err(invalid(key));
    }
    Ok(s)
}

fn reserved(s: &str) -> bool {
    ["target-", "resources-", "code-", "import-"]
        .iter()
        .any(|prefix| {
            s.strip_prefix(prefix).is_some_and(|suffix| {
                let token = suffix.split('-').next().unwrap_or_default();
                matches!(token.len(), 32 | 64) && token.bytes().all(|b| b.is_ascii_hexdigit())
            })
        })
}

fn pinned(store: &Store, run: &Reference, r: &Value, kind: &str) -> Result<Value> {
    if r["kind"] != kind || r["run"] != run.id {
        return Err(invalid("reference scope"));
    }
    store.resolve(r)
}

fn register(
    project: &Project,
    store: &Store,
    run: &Reference,
    source: &str,
    d: &Value,
    producer: &str,
) -> Result<()> {
    fields(d, "role schemas interpretation", "clocks target metadata")?;
    let role = id(d, "role")?;
    if reserved(source)
        || matches!(
            role,
            "probe" | "collection" | "resources" | "capture" | "native"
        )
    {
        return Err(invalid("reserved source or role"));
    }
    let target = if let Some(target) = d.get("target") {
        pinned(store, run, target, "target")?;
        Some(TargetRef {
            project: run.project.clone(),
            run: run.id.clone(),
            id: id(target, "id")?.into(),
        })
    } else {
        None
    };
    let mut clocks = vec![];
    if let Some(entries) = d.get("clocks") {
        for c in entries.as_array().ok_or_else(|| invalid("clocks"))? {
            fields(c, "id ticks_per_second description", "")?;
            text(c, "description")?;
            clocks.push(serde_json::from_value::<Clock>(c.clone())?);
        }
    }
    let def = SourceDefinition {
        id: source.into(),
        target,
        clocks,
        interpretation: id(d, "interpretation")?.into(),
        schemas: vec![],
        metadata: json!({"external":producer,"role":role,"metadata":d["metadata"]}),
    }
    .with_custom_schemas(CustomSchemas::parse(&d["schemas"])?)?;
    project.register_source(run, def)?;
    Ok(())
}

fn record(mut v: Value) -> Result<Record> {
    fields(
        &v,
        "id schema subject payload",
        "function operation location time",
    )?;
    for k in ["function", "operation", "location"] {
        if v.get(k).is_some() {
            text(&v, k)?;
        }
    }
    if let Some(t) = v.get("time") {
        fields(t, "clock start uncertainty", "end")?;
        if t.get("end").is_some_and(|n| !n.is_i64()) {
            return Err(invalid("time.end"));
        }
    }
    v["schema_version"] = json!(1);
    Ok(serde_json::from_value(v)?)
}

fn annotation(
    store: &Store,
    run: &Reference,
    action: &str,
    d: &Value,
    allow_check: bool,
) -> Result<u64> {
    let key = id(d, "id")?;
    let predecessor = if let Some(r) = d.get("corrects") {
        let kind = if action == "relationship" {
            "relationship"
        } else {
            "context"
        };
        let prior = pinned(store, run, r, kind)?;
        if prior["origin"] != "Contributed" {
            return Err(invalid("predecessor origin"));
        }
        Some(id(r, "id")?.to_owned())
    } else {
        None
    };
    if action == "relationship" {
        fields(d, "id from to kind", "metadata corrects")?;
        let endpoint = |r: &Value| -> Result<RecordRef> {
            if r["kind"] != "record" {
                return Err(invalid("relationship endpoint"));
            }
            store.resolve(r)?;
            Ok(RecordRef {
                project: run.project.clone(),
                run: id(r, "run")?.into(),
                source: id(r, "source")?.into(),
                id: id(r, "id")?.into(),
            })
        };
        return store.project().add_relationship(
            run,
            Relationship {
                id: key.into(),
                from: endpoint(&d["from"])?,
                to: endpoint(&d["to"])?,
                kind: id(d, "kind")?.into(),
                origin: Origin::Contributed,
                metadata: d["metadata"].clone(),
                corrects: predecessor,
            },
        );
    }
    let check = action == "check";
    let (subject, value) = if check {
        fields(d, "id scope outcome", "oracle output corrects")?;
        if !allow_check
            || text(d, "scope")?.len() > 1024
            || !matches!(d["outcome"].as_str(), Some("passed" | "failed" | "missing"))
        {
            return Err(invalid("check grant or verdict"));
        }
        let mut value = json!({"scope":d["scope"],"outcome":d["outcome"]});
        for k in ["oracle", "output"] {
            if let Some(r) = d.get(k) {
                store.resolve(r)?;
                value[k] = r.clone();
            }
        }
        ("hunin.output-check", value)
    } else {
        fields(d, "id subject value", "corrects")?;
        (id(d, "subject")?, d["value"].clone())
    };
    store.project().contribute_context(
        run,
        Context {
            id: key.into(),
            subject: subject.into(),
            origin: Origin::Contributed,
            value,
            corrects: predecessor,
        },
        check,
    )
}

pub fn publish(
    project: &Project,
    args: &Value,
    producer: &str,
    allow_check: bool,
) -> Result<Value> {
    if producer.trim().is_empty() || producer.len() > 256 || producer.contains(char::is_control) {
        return Err(Error::NotFound("producer grant".into()));
    }
    let run = project.reference(id(args, "run")?);
    let store = Store::new(project.clone());
    let d = &args["details"];
    let action = text(args, "action")?;
    let mut receipt = json!({"action":action,"run":run.id});
    let registration = |kind: &str, key: &str| -> Result<u64> {
        store.resolve(&json!({"kind":kind,"run":run.id,"id":key,"view":project.revision()?}))?["revision"].as_u64().ok_or_else(||invalid("registration revision"))
    };
    let revision = if matches!(action, "target" | "check" | "context" | "relationship") {
        if args.get("source").is_some() {
            return Err(invalid("source"));
        }
        let key = id(d, "id")?;
        receipt["id"] = json!(key);
        if action == "target" {
            fields(d, "id identity", "")?;
            if reserved(key) {
                return Err(invalid("reserved target"));
            }
            project.register_target(&run, key, d["identity"].clone(), false)?;
            registration("target", key)?
        } else {
            annotation(&store, &run, action, d, allow_check)?
        }
    } else {
        let source = id(args, "source")?;
        receipt["source"] = json!(source);
        if action == "source" {
            register(project, &store, &run, source, d, producer)?;
            registration("source", source)?
        } else {
            let handle = project.source(&run, source)?;
            let def = handle.definition()?;
            if def.metadata["producer"]["external"] != producer || def.custom_schemas()?.is_empty()
            {
                return Err(Error::NotFound("producer grant".into()));
            }
            match action {
                "ready" => {
                    fields(d, "coverage", "")?;
                    let c = &d["coverage"];
                    fields(c, "boundary population", "")?;
                    text(c, "boundary")?;
                    text(c, "population")?;
                    handle.ready(c.clone())?
                }
                "deliver" => {
                    fields(d, "delivery records", "")?;
                    let key = id(d, "delivery")?;
                    let rows = d["records"]
                        .as_array()
                        .filter(|a| (1..=256).contains(&a.len()))
                        .ok_or_else(|| invalid("records"))?;
                    if !handle.status()?.ready {
                        return Err(invalid("source not ready"));
                    }
                    let records = rows
                        .iter()
                        .cloned()
                        .map(record)
                        .collect::<Result<Vec<_>>>()?;
                    let outcome = handle.append_batch(key, &records)?;
                    receipt["delivery"] = json!(key);
                    receipt["inserted"] = json!(outcome.inserted);
                    receipt["replayed"] = json!(outcome.replayed);
                    outcome.revision
                }
                "gap" => {
                    fields(d, "id detail", "schemas")?;
                    let key = id(d, "id")?;
                    text(d, "detail")?;
                    if let Some(s) = d.get("schemas") {
                        let schemas = def.custom_schemas()?;
                        let mut seen = BTreeSet::new();
                        if !s.as_array().is_some_and(|a| {
                            !a.is_empty()
                                && a.iter().all(|n| {
                                    n.as_str().is_some_and(|name| {
                                        schemas.get(name).is_some() && seen.insert(name)
                                    })
                                })
                        }) {
                            return Err(invalid("gap schemas"));
                        }
                    }
                    receipt["id"] = json!(key);
                    handle.report_gap(key, d.clone())?
                }
                "close" => {
                    fields(d, "outcome schemas", "")?;
                    if !matches!(
                        d["outcome"].as_str(),
                        Some("complete" | "incomplete" | "failed")
                    ) {
                        return Err(invalid("close outcome"));
                    }
                    handle.close(d.clone())?
                }
                _ => return Err(invalid("action")),
            }
        }
    };
    receipt["revision"] = json!(revision);
    Ok(receipt)
}
