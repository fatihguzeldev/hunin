use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use hunin_core::query::{Direction, FieldFilter, Query, RecordRef};
use hunin_core::records::Record;
use hunin_runtimes::source_maps::BoundMap;
use std::collections::BTreeMap;

pub(super) fn page(
    p: &Project,
    run: &Reference,
    view: u64,
    d: &Value,
    pos: &Value,
) -> Result<Value> {
    let mut q = Query::new(run.clone());
    let dimension = |k: &str| d.get(k).map(|_| text(d, k).map(String::from)).transpose();
    q.source = dimension("source")?;
    q.schema = dimension("schema")?;
    q.subject = dimension("subject")?;
    q.location = dimension("location")?;
    q.function = dimension("function")?;
    q.operation = dimension("operation")?;
    if let Some(t) = d.get("time") {
        fields(t, &["clock", "start", "end"])?;
        q.time = Some(serde_json::from_value(t.clone())?);
    }
    if let Some(f) = d.get("filter") {
        for (k, v) in f.as_object().ok_or_else(invalid)? {
            q.fields.push(FieldFilter {
                name: k.clone(),
                value: v.clone(),
            })
        }
    }
    let version = d
        .get("version")
        .map(|v| {
            v.as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0)
                .ok_or_else(invalid)
        })
        .transpose()?;
    if (q.source.is_none() && (q.time.is_some() || q.schema.is_some()))
        || (q.schema.is_none() && (d.get("filter").is_some() || version.is_some()))
    {
        return Err(invalid());
    }
    let mut data = json!({});
    let mut contracts = BTreeMap::new();
    if let Some(s) = &q.source {
        let coverage = p.custom_coverage(run, s, view)?;
        let source = Store::new(p.clone())
            .resolve(&json!({"kind":"source","run":run.id,"view":view,"id":s}))?;
        data["source"] = json!({"kind":"source","id":s,"run":run.id,"view":view});
        data["closed"] = source["closed"].clone();
        data["cutoff"] = source["cutoff"].clone();
        if let Some(schema) = &q.schema {
            let count = source["definition"]["schemas"]
                .as_array()
                .ok_or_else(invalid)?
                .iter()
                .filter(|a| a["name"] == *schema && version.is_none_or(|v| v == a["version"]))
                .count();
            if count == 0
                || (count > 1 && d.get("filter").is_some())
                || (version.is_some() && coverage.get(schema).is_some())
            {
                return Err(invalid());
            }
            if let Some(status) = coverage.get(schema) {
                data["coverage"] = status.clone();
            }
        }
        if data.get("coverage").is_none() {
            data["coverage"] = json!({"schemas":coverage,"outcome":source["outcome"]})
        }
        contracts.insert(s.clone(), coverage);
    }
    let page = p.query_at(&q, limits(false), view, version, decode(pos)?.as_ref())?;
    let mut rows = vec![];
    for entry in page.records {
        let id = entry.reference.id;
        let s = entry.reference.source;
        let mut row = if let Some(record) = entry.record {
            serde_json::to_value(record)?
        } else {
            json!({"bytes":entry.value.bytes,"details":"value"})
        };
        row["ref"] = json!({"kind":"record","run":run.id,"source":s,"id":id,"view":view});
        if let Some(schema) = row["schema"].as_str() {
            if !contracts.contains_key(&s) {
                contracts.insert(s.clone(), p.custom_coverage(run, &s, view)?);
            }
            if let Some(status) = contracts[&s].get(schema) {
                row["digest"] = status["digest"].clone();
            }
        }
        rows.push(row);
    }
    data["records"] = Value::Array(rows);
    data["continuation"] = json!(page.continuation);
    data["more"] = json!(if page.continuation.is_some() {
        "yes"
    } else {
        "no"
    });
    Ok(data)
}

pub(super) fn value(p: &Project, r: &Value, d: &Value, view: u64) -> Result<Value> {
    let run = p.reference(text(r, "run")?);
    let id = text(r, "id")?;
    let (source, record) = match text(r, "kind")? {
        "record" => (text(r, "source")?, Some(id)),
        "source" => (id, None),
        _ => return Err(invalid()),
    };
    let offset = d["offset"].as_u64().ok_or_else(invalid)? as usize;
    let length = d["length"]
        .as_u64()
        .filter(|n| (1..=45000).contains(n))
        .ok_or_else(invalid)? as usize;
    let stored = p.value_reference(&run, source, record, view)?;
    let chunk = p.read_value(&stored, offset, length)?;
    Ok(json!({
        "ref": r, "offset": offset, "base64": STANDARD.encode(&chunk.bytes),
        "total_bytes": stored.bytes, "next_offset": chunk.next_offset
    }))
}

pub(super) fn related(
    p: &Project,
    r: &Value,
    view: u64,
    action: &str,
    d: &Value,
    pos: &Value,
) -> Result<Value> {
    let run = p.reference(text(r, "run")?);
    let source = text(r, "source")?;
    let reference = RecordRef {
        project: p.id().into(),
        run: run.id.clone(),
        source: source.into(),
        id: text(r, "id")?.into(),
    };
    let row = p.record(&reference, Some(view))?;
    if action == "links" {
        let direction = match d.get("direction").map(Value::as_str) {
            None | Some(Some("forward")) => Direction::Forward,
            Some(Some("reverse")) => Direction::Reverse,
            _ => return Err(invalid()),
        };
        return Ok(serde_json::to_value(p.relationships(
            &reference,
            direction,
            Some(view),
            limits(false),
            decode(pos)?.as_ref(),
        )?)?);
    }
    let mut query = Query::new(run);
    query.source = Some(source.into());
    match (action, row.schema.as_str()) {
        ("mapping", "sourcemap.header") => mapping(p, query, row, view, r, d),
        ("stack", "v8.sample") => sample_stack(p, query, reference, row, view, r),
        _ => Err(invalid()),
    }
}

fn mapping(
    p: &Project,
    mut q: Query,
    header: Record,
    view: u64,
    r: &Value,
    details: &Value,
) -> Result<Value> {
    let coordinate = |key: &str| {
        details[key]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(invalid)
    };
    let line = coordinate("line")?;
    let column = coordinate("column")?;
    q.subject = Some(header.subject.clone());
    let mut records = vec![header];
    for schema in ["sourcemap.source", "sourcemap.segment"] {
        q.schema = Some(schema.into());
        let page = p.query_at(
            &q,
            QueryLimits {
                max_rows: 1023,
                max_bytes: 2 * 1024 * 1024,
            },
            view,
            None,
            None,
        )?;
        if page.continuation.is_some() {
            return Err(Error::Limit("source map exceeds read budget".into()));
        }
        for entry in page.records {
            records.push(entry.record.ok_or_else(invalid)?);
        }
    }
    let map = BoundMap::from_records(&records).map_err(|e| Error::Invalid(e.to_string()))?;
    let position = map.lookup(line, column).map(|v| {
        json!({
            "source": v.source, "name": v.name, "line": v.line, "column": v.column
        })
    });
    Ok(json!({"ref": r, "binding": map.binding(), "position": position}))
}

fn sample_stack(
    p: &Project,
    mut q: Query,
    reference: RecordRef,
    sample: Record,
    view: u64,
    r: &Value,
) -> Result<Value> {
    q.schema = Some("v8.edge".into());
    let edges = p.query_at(
        &q,
        QueryLimits {
            max_rows: 1900,
            max_bytes: 3 * 1024 * 1024,
        },
        view,
        None,
        None,
    )?;
    if edges.continuation.is_some() {
        return Err(Error::Limit("stack edges exceed read budget".into()));
    }
    let mut callers = stack::Callers::default();
    for edge in edges.records {
        callers.push(&edge.record.ok_or_else(invalid)?)?;
    }
    let stack = callers.resolve(p, reference, &sample, view)?;
    let frames: Vec<_> = stack
        .frames
        .into_iter()
        .map(|frame| {
            json!({
                "function": frame.function,
                "location": frame.location,
                "ref": {
                    "kind": "record", "run": r["run"], "source": r["source"],
                    "id": frame.id, "view": view
                }
            })
        })
        .collect();
    Ok(json!({
        "ref": r, "stack": frames, "truncated": stack.truncated, "order": "sampled leaf first"
    }))
}
