//! queries for a host-authorized whole project. read paths never acquire
//! a writable project or ask the execution controller to recover work.
use crate::knowledge::{Calculation, access::Evaluator};
use hunin_core::{
    knowledge::{
        Store,
        retrieval::{Access, Reader, session_key},
    },
    project::{Error, Project, ProjectBinding, Reference, Result},
    query::{CatalogCursor, QueryLimits},
};
use serde_json::{Value, json};
use std::path::Path;

pub mod profiles;
mod records;
pub mod stack;

pub(crate) struct ProjectRead<'a>(pub(crate) &'a ProjectBinding);
impl Access for ProjectRead<'_> {
    fn generation(&self, b: &ProjectBinding) -> Option<u64> {
        (self.0 == b).then_some(1)
    }
    fn permits(&self, _: &Value) -> bool {
        true
    }
}

fn invalid() -> Error {
    Error::Invalid("invalid read arguments".into())
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
        .ok_or_else(invalid)
}
fn fields(v: &Value, allowed: &[&str]) -> Result<()> {
    if v.as_object()
        .is_none_or(|o| o.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        return Err(invalid());
    }
    Ok(())
}

fn read(root: &Path, b: &ProjectBinding, args: &Value, tool: &str) -> Result<Value> {
    let store = Store::new(Project::open_read_only(root, b)?);
    let project = store.project();
    let access = Evaluator {
        project,
        grant: &ProjectRead(b),
    };
    let reader = store.reader(session_key()?, &access);
    let (mut request, position) = if args.get("cursor").is_some() {
        fields(args, &["project", "cursor"])?;
        let saved = reader.resume_cursor(tool, text(args, "cursor")?)?;
        (saved["arguments"].clone(), saved["position"].clone())
    } else {
        (args.clone(), Value::Null)
    };
    request
        .as_object_mut()
        .ok_or_else(invalid)?
        .remove("project");
    let mut data = if tool == "find" {
        search(&store, &reader, &request, &position)?
    } else {
        inspect(&store, &reader, &request, &position)?
    };
    project.check_binding(b)?;
    let view = data
        .get("view")
        .cloned()
        .unwrap_or(json!(project.revision()?));
    let mut reply = json!({"status":"complete","view":view});
    let obj = data.as_object_mut().ok_or_else(invalid)?;
    obj.remove("binding");
    obj.remove("view");
    for key in ["search", "cutoff", "more", "reasons"] {
        if let Some(v) = obj.remove(key) {
            reply[key] = v;
        }
    }
    let next = obj
        .remove("continuation")
        .filter(|v| !v.is_null())
        .or_else(|| obj.remove("browse"));
    if let Some(position) = next {
        if tool == "find" {
            request["mode"] = json!("browse");
        }
        reply["cursor"] =
            json!(reader.cursor(tool, &json!({"arguments":request,"position":position}))?);
    }
    if reply["search"] == "partial" {
        reply["status"] = json!("incomplete");
    }
    reply["data"] = data;
    Ok(reply)
}

pub fn find(root: &Path, b: &ProjectBinding, args: &Value) -> Result<Value> {
    read(root, b, args, "find")
}
pub fn open(root: &Path, b: &ProjectBinding, args: &Value) -> Result<Value> {
    read(root, b, args, "open")
}

fn limits(short: bool) -> QueryLimits {
    QueryLimits {
        max_rows: if short { 3 } else { 64 },
        max_bytes: if short { 3000 } else { 42000 },
    }
}

fn search(store: &Store, reader: &Reader, q: &Value, pos: &Value) -> Result<Value> {
    if q.get("catalog").is_some() && (q.get("selector").is_some() || q.get("scope").is_some()) {
        return Err(invalid());
    }
    if q.get("selector").is_none() && q.get("scope").is_none() && q.get("catalog").is_none() {
        return Err(invalid());
    }
    let mut request = q.clone();
    let obj = request.as_object_mut().ok_or_else(invalid)?;
    if let Some(c) = obj.remove("catalog") {
        let short = q["mode"] != "browse";
        if matches!(c.as_str(), Some("runs" | "receipts" | "requests")) {
            fields(q, &["catalog", "mode"])?;
            return match c.as_str() {
                Some("runs") => {
                    let cursor = decode(pos)?;
                    let page = store.project().all_runs(limits(short), cursor.as_ref())?;
                    let items=page.items.iter().map(|i|json!({"ref":{"kind":"run","id":i.reference.id,"view":page.revision},"investigation":i.investigation.id,"revision":i.created_revision,"label":i.label})).collect::<Vec<_>>();
                    Ok(
                        json!({"items":items,"view":page.revision,"more":if page.continuation.is_some(){"yes"}else{"no"},"continuation":page.continuation}),
                    )
                }
                Some("requests") => {
                    if !pos.is_null() {
                        obj.insert("continuation".into(), pos.clone());
                    }
                    reader.requests(&request)
                }
                _ => {
                    let view = pos["view"].as_u64().unwrap_or(store.project().revision()?);
                    let before = pos["before"].as_u64().unwrap_or(view + 1);
                    let mut items =
                        store.receipts(None, None, Some(before), limits(short).max_rows)?;
                    while items.len() > 1
                        && serde_json::to_vec(&items)?.len() > limits(short).max_bytes
                    {
                        items.pop();
                    }
                    let next = items
                        .last()
                        .map(|i| json!({"view":view,"before":i["revision"]}));
                    Ok(
                        json!({"items":items,"view":view,"more":if next.is_some(){"unknown"}else{"no"},"continuation":next}),
                    )
                }
            };
        }
        obj.insert("scope".into(), c);
    }
    if let Some(filters) = obj.remove("filters") {
        fields(&filters, &["run", "investigation", "source", "schema"])?;
        obj.extend(filters.as_object().unwrap().clone());
    }
    if !pos.is_null() {
        obj.insert("continuation".into(), pos.clone());
    }
    reader.search(&request)
}

fn decode<T: serde::de::DeserializeOwned>(pos: &Value) -> Result<Option<T>> {
    if pos.is_null() {
        Ok(None)
    } else {
        Ok(Some(serde_json::from_value(pos.clone())?))
    }
}

pub(crate) fn method_at(mut entry: Value, view: u64) -> Value {
    let mut definition = entry["body"]["definition"].take();
    definition["selectors"] = entry["selectors"].take();
    json!({"ref":{"kind":"entry","id":entry["entry_id"],"view":view},"definition":definition})
}

pub(crate) fn active_method(store: &Store, view: u64, method: &Value) -> Result<Option<Value>> {
    if let Some(key) = method.as_str() {
        return Ok(store
            .head(key, view)?
            .filter(|entry| entry["body"]["action"] == "register")
            .map(|entry| method_at(entry, view)));
    }
    if method["kind"] != "entry" || method["view"].as_u64().is_none_or(|v| v > view) {
        return Err(invalid());
    }
    // a historical reference must still be the active head at the planning
    // or execution boundary. preserve its exact identity for the host binding.
    let entry = store.resolve(method)?;
    if entry["kind"] != "capability" || entry["body"]["action"] != "register" {
        return Ok(None);
    }
    let definition = &entry["body"]["definition"];
    let head = store.head(text(definition, "key")?, view)?;
    Ok(head
        .filter(|h| h["entry_id"] == entry["entry_id"])
        .map(|_| json!({"ref":method,"definition":definition})))
}

pub(crate) fn checks(store: &Store, run: &Reference, view: u64) -> Result<Value> {
    let project = store.project();
    let mut data = json!({"checks":project.output_checks(run, view)?});
    if store.launch(run, view)?.is_some() {
        data["outputs"] = Calculation::new(project).outputs(run, view)?;
    }
    Ok(data)
}

fn inspect(store: &Store, reader: &Reader, q: &Value, pos: &Value) -> Result<Value> {
    let p = store.project();
    let action = q["action"].as_str().unwrap_or("detail");
    let empty = json!({});
    let d = q.get("details").unwrap_or(&empty);
    let allowed: &[&str] = match action {
        "records" => &[
            "source",
            "schema",
            "version",
            "filter",
            "subject",
            "function",
            "location",
            "operation",
            "time",
        ],
        "value" => &["offset", "length"],
        "events" => &["source"],
        "delivery" => &["source", "delivery"],
        "export" => &["refs"],
        "resume" => &["section", "mode"],
        "refresh" => &["since"],
        "links" => &["direction"],
        "mapping" => &["line", "column"],
        _ => &[],
    };
    fields(d, allowed)?;
    let lookup = &q["lookup"];
    if q.get("wait_ms").is_some() && lookup.get("request_id").is_none() {
        return Err(invalid());
    }
    if action == "storage" && q.get("ref").is_none() && q.get("lookup").is_none() {
        return Ok(json!({"storage":p.storage_report()?}));
    }
    if action == "export" && d.get("refs").is_some() {
        if q.get("ref").is_some() || q.get("lookup").is_some() {
            return Err(invalid());
        }
        return reader.export(&p.binding(), d["refs"].as_array().ok_or_else(invalid)?);
    }
    if q.get("ref").is_some() == q.get("lookup").is_some() {
        return Err(invalid());
    }
    let mut view = p.revision()?;
    let mut r = if let Some(r) = q.get("ref") {
        if r.get("project").is_some_and(|b| *b != json!(p.binding())) {
            return Err(Error::ForeignProject);
        }
        view = r["view"]
            .as_u64()
            .filter(|v| *v <= view)
            .ok_or_else(invalid)?;
        r.clone()
    } else {
        if lookup.get("delivery").is_some() {
            fields(lookup, &["run", "source", "delivery"])?;
            if !matches!(action, "delivery" | "detail") || d != &empty {
                return Err(invalid());
            }
            return p.delivery(
                &p.reference(text(lookup, "run")?),
                text(lookup, "source")?,
                text(lookup, "delivery")?,
                view,
            );
        }
        let (k, id) = lookup
            .as_object()
            .filter(|o| o.len() == 1)
            .and_then(|o| o.iter().next())
            .ok_or_else(invalid)?;
        if k == "request_id" {
            if action != "detail" {
                return Err(invalid());
            }
            if let Some(v) = store.receipt(text(lookup, k)?)? {
                return Ok(json!({"receipt":v,"view":view}));
            }
            let reference = json!({"kind":"request","id":id});
            let until = std::time::Instant::now()
                + std::time::Duration::from_millis(q["wait_ms"].as_u64().unwrap_or(0).min(2000));
            loop {
                let mut result = reader.open(&reference)?;
                let original = &result["original"];
                if !matches!(original["state"].as_str(), Some("accepted" | "dispatched"))
                    || std::time::Instant::now() >= until
                {
                    result["receipt"] = json!({"request_id":id,"run":original["run_id"],"phase":original["state"],"action":original["action"]});
                    return Ok(result);
                }
                std::thread::sleep(
                    until
                        .saturating_duration_since(std::time::Instant::now())
                        .min(std::time::Duration::from_millis(25)),
                );
            }
        }
        if !matches!(k.as_str(), "run" | "investigation" | "entry") {
            return Err(invalid());
        }
        json!({"kind":k,"id":id,"view":view})
    };
    if !pos.is_null()
        && let Some(pinned) = pos.get("view").and_then(Value::as_u64)
    {
        view = pinned;
        r["view"] = json!(view);
    }
    let id = text(&r, "id")?;
    let kind = text(&r, "kind")?;
    if kind == "run" {
        fields(&r, &["kind", "view", "id", "project"])?;
    }
    let run = p.reference(id);
    let position = pos.get("position").unwrap_or(pos);
    let mut answer = match action {
        "detail" | "assess" => reader.open(&r)?,
        "export" => reader.export(&p.binding(), &[r.clone()])?,
        "resume" | "refresh" if kind == "investigation" => {
            let mut args = d.clone();
            args["investigation"] = json!(id);
            args["view"] = json!(view);
            if !position.is_null() {
                args["continuation"] = position.clone();
            }
            if action == "refresh" {
                reader.refresh(&args)?
            } else {
                reader.resume(&args)?
            }
        }
        "checks" if kind == "run" => checks(store, &run, view)?,
        "delivery" if kind == "run" => {
            p.delivery(&run, text(d, "source")?, text(d, "delivery")?, view)?
        }
        "sources" | "targets" | "events" if kind == "run" => {
            catalog(p, &run, view, action, d, position)?
        }
        "records" if kind == "run" => records::page(p, &run, view, d, position)?,
        "value" => records::value(p, &r, d, view)?,
        "links" | "stack" | "mapping" if kind == "record" => {
            records::related(p, &r, view, action, d, position)?
        }
        "links" => reader.open(&r)?,
        _ => return Err(invalid()),
    };
    if action == "assess" || q.get("use").is_some() || q.get("target").is_some() {
        if !matches!(action, "assess" | "detail") {
            return Err(invalid());
        }
        let uses = q["use"]
            .as_array()
            .map_or_else(|| vec![&q["use"]], |a| a.iter().collect());
        let uses = uses
            .into_iter()
            .map(|v| v.as_str().ok_or_else(invalid))
            .collect::<Result<Vec<_>>>()?;
        answer["assessment"] = Calculation::new(p).evaluate(&r, &q["target"], &uses, view)?;
    }
    if let Some(next) = answer.get("continuation").filter(|v| !v.is_null()) {
        answer["continuation"] = json!({"position":next,"view":view});
    }
    answer["view"] = json!(view);
    Ok(answer)
}

fn catalog(
    p: &Project,
    run: &Reference,
    view: u64,
    action: &str,
    d: &Value,
    pos: &Value,
) -> Result<Value> {
    let cursor: Option<CatalogCursor> = decode(pos)?;
    let mut result =
        match action {
            "targets" => {
                serde_json::to_value(p.targets(
                    run,
                    limits(false),
                    Some(&cursor.unwrap_or_else(|| {
                        CatalogCursor::targets(p.binding(), run.id.clone(), view)
                    })),
                )?)?
            }
            "events" => {
                let source = text(d, "source")?;
                serde_json::to_value(p.source_events(
                    run,
                    source,
                    limits(false),
                    Some(&cursor.unwrap_or_else(|| {
                        CatalogCursor::events(p.binding(), run.id.clone(), source.into(), view)
                    })),
                )?)?
            }
            _ => {
                serde_json::to_value(p.sources(
                    run,
                    limits(false),
                    Some(&cursor.unwrap_or_else(|| {
                        CatalogCursor::sources(p.binding(), run.id.clone(), view)
                    })),
                )?)?
            }
        };
    let mut items = result["items"].take();
    for item in items.as_array_mut().unwrap() {
        if action == "sources" {
            item["ref"] = json!({"kind":"source","run":run.id,"id":item["id"],"view":view});
            item["coverage"] = p.custom_coverage(run, text(item, "id")?, view)?;
            let source = p.source(run, text(item, "id")?)?;
            if let Some(seal) = source.sealed_input(view)? {
                item["import"] = json!({"staged_rows":seal.rows,"committed_rows":source.published_profile_rows(view)?,
                    "staged_bytes":seal.bytes,"sha256":seal.sha256,"sealed_file_available_now":seal.available(p)?,
                    "replay_source":seal.attempt()});
            }
            if !item["definition"]["value"].is_null() {
                item["definition"] = item["definition"]["value"].take();
            }
        } else if action == "events" {
            item["ref"] = json!({"kind":"source_event","run":run.id,"source":item["source"],"id":item["id"],"event_kind":item["kind"],"view":view});
        } else {
            item["ref"] =
                json!({"kind":"target","run":run.id,"id":item["reference"]["id"],"view":view});
        }
    }
    result.as_object_mut().unwrap().remove("items");
    result[action] = items;
    Ok(result)
}
