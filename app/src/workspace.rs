use super::*;
use crate::access::Scope;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hunin_project::{Change, MAX_BYTES, View, digest, id};
use std::{fs, io::Read};

pub fn regular_file(input: &Value) -> Result<fs::File> {
    let path = Path::new(text(input, "path")?);
    ensure!(path.metadata()?.is_file(), "input must be a regular file");
    let mut open = fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NONBLOCK);
    }
    let file = open.open(path)?;
    ensure!(file.metadata()?.is_file(), "input must be a regular file");
    Ok(file)
}
pub fn file(input: &Value) -> Result<Vec<u8>> {
    let file = regular_file(input)?;
    let mut bytes = vec![];
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_BYTES, "input exceeds 64 MiB");
    if let Some(hash) = input.get("sha256") {
        ensure!(hash == &digest(&bytes), "input changed since inspection");
    }
    Ok(bytes)
}

fn limit(args: &Value, default: u64, max: u64) -> Result<usize> {
    let n = args["limit"].as_u64().unwrap_or(default);
    ensure!((1..=max).contains(&n), "limit must be between 1 and {max}");
    Ok(n as usize)
}

mod inspection;
mod reevaluate;
pub use reevaluate::save as save_reevaluation;
mod search;
pub use inspection::{inspect, read_inspection, save_inspection};

pub fn artifact(
    c: &Change,
    recording: &str,
    source: &str,
    format: &str,
    bytes: &[u8],
    bindings: Option<&Value>,
) -> Result<Value> {
    let mut metadata = c.retain(recording, source, format, bytes)?;
    interpret(
        c,
        recording,
        source,
        format,
        &mut metadata,
        bindings.and_then(|b| b["required_event"].as_str()),
        hunin_analysis::decode_bound(format, bytes, bindings),
    )?;
    Ok(metadata)
}

fn interpret(
    c: &Change,
    recording: &str,
    source: &str,
    format: &str,
    metadata: &mut Value,
    required_event: Option<&str>,
    decoded: Result<Vec<Value>>,
) -> Result<()> {
    let interpretation = decoded.and_then(|rows| {
        if matches!(format, "instruments-xml" | "metal-xml") {
            let tables = rows
                .iter()
                .filter_map(|r| r.get("table").or_else(|| r.get("schema"))?.as_str())
                .collect::<std::collections::BTreeSet<_>>();
            metadata["tables"] = json!(tables);
        }
        let receipt = c.interpret(recording, source, text(metadata, "id")?, &rows)?;
        metadata["delivery"] = receipt;
        // Only the capture plan can require a closing event. Retain the
        // decoded prefix even if the requested boundary is unverified.
        if let Some(event) = required_event {
            let observed = rows
                .iter()
                .any(|r| r["type"] == event && r["time_ns"].is_i64());
            metadata["required_event"] = json!({"type":event,"observed":observed});
            ensure!(
                observed,
                "missing {event} event, shutdown coverage unverified"
            );
        }
        ensure!(
            !rows.iter().any(|r| r["lost"] == true),
            "profile reports sample loss"
        );
        Ok(())
    });
    match interpretation {
        Ok(()) => metadata["interpretation"] = json!("complete"),
        Err(e) => {
            metadata["interpretation"] = json!(if metadata.get("delivery").is_some() {
                "partial"
            } else {
                "unavailable"
            });
            metadata["reason"] = json!(format!("{e:#}"));
        }
    }
    c.record_interpretation(recording, metadata)
}

pub fn import(c: &Change, args: &Value) -> Result<Value> {
    let bytes = file(args)?;
    let recording = id();
    let format = text(args, "format")?;
    let mut draft = json!({"kind":"recording","id":recording,"title":args["title"],"status":"active","origin":"import","format":format});
    if let Some(owner) = args.get("late_for") {
        let owner = owner
            .as_str()
            .context("late_for must identify a closed recording")?;
        let prior = c.get(owner)?;
        let sha = text(args, "sha256")?;
        let matches =
            |f: &Value| f["format"] == format && f["size"] == bytes.len() && f["sha256"] == sha;
        let cleanup = &prior["cleanup"];
        let late_profile = cleanup["status"] == "retained"
            && cleanup["late_files"]
                .as_array()
                .is_some_and(|files| files.iter().any(matches));
        let trace = &cleanup["instruments"];
        ensure!(
            prior["kind"] == "recording"
                && !active(&prior["status"])
                && (late_profile || trace["status"] == "retained" && matches(&trace["archive"])),
            "late profile does not match retained evidence"
        );
        draft["links"] = json!([owner]);
        draft["versions"] = json!({(owner):prior["version"]});
        draft["late_for"] = json!(owner);
        draft["scope"] = json!(
            "separate late output, may include work after original observation. no completion inference"
        );
    }
    let mut data = c.put(draft)?;
    let original = artifact(c, &recording, "import", format, &bytes, None)?;
    data["status"] = json!(if original["interpretation"] == "complete" {
        "complete"
    } else {
        "partial"
    });
    data["summary"] = json!({"original":original,"coverage":"unknown","provenance":"imported"});
    c.put(data.clone())?;
    Ok(json!({"id":recording,"status":data["status"],"original":original}))
}

fn bytes_page(args: &Value, bytes: &[u8]) -> Result<Value> {
    let offset = args["offset"].as_u64().unwrap_or_default() as usize;
    ensure!(offset <= bytes.len(), "invalid byte offset");
    let end = bytes.len().min(offset + limit(args, 16384, 65536)?);
    Ok(
        json!({"base64":STANDARD.encode(&bytes[offset..end]),"offset":offset,"size":bytes.len(),"next_offset":(end<bytes.len()).then_some(end)}),
    )
}

fn page(args: &Value, mut rows: Vec<Value>) -> Result<Value> {
    let len = rows.len();
    let offset = args["offset"].as_u64().unwrap_or_default() as usize;
    ensure!(offset <= len, "invalid offset");
    let end = len.min(offset + limit(args, 100, 1000)?);
    Ok(
        json!({"items":rows.drain(offset..end).collect::<Vec<_>>(),"total":len,"next_offset":(end<len).then_some(end)}),
    )
}

pub fn active(status: &Value) -> bool {
    matches!(
        status.as_str(),
        Some("active" | "accepted" | "pending" | "paused" | "running")
    )
}

pub fn get(v: &View, id: &str) -> Result<Value> {
    let mut item = v.get(id)?;
    if item["kind"] == "recording" {
        item["originals"] = json!(v.originals(id)?);
    }
    if let Some(links) = item["links"].as_array() {
        let mut missing = vec![];
        for target in links {
            if v.find(target.as_str().context("invalid link")?)?.is_none() {
                missing.push(target);
            }
        }
        if !missing.is_empty() {
            if item["kind"] == "selection" || item["kind"] == "comparison" {
                bail!("saved evidence unavailable");
            }
            item["unavailable"] = json!(missing);
        }
    }
    Ok(item)
}

pub fn browse(v: &View, op: &str, args: &Value, scope: Option<&Scope>) -> Result<Value> {
    let resolve = |id: &str| match scope {
        Some(policy) => {
            let mut item = policy.item(v, id)?;
            if item["kind"] == "recording" && policy.whole_item(id) {
                item["originals"] = json!(v.originals(id)?);
            }
            Ok(item)
        }
        None => get(v, id),
    };
    let id = args["id"].as_str().unwrap_or_default();
    match op {
        "compare_saved" => comparisons::read(v, args, scope),
        "space" if scope.is_none() => v.capacity(),
        "status" => search::status(v, args, scope),
        "get" | "wait" => {
            let mut item = resolve(id)?;
            knowledge::describe(v, &mut item, scope)?;
            Ok(item)
        }
        "relevance" | "changes" | "related" => knowledge::read(v, op, args, scope),
        "request" => {
            let mut receipt = v.receipt(text(args, "request")?)?;
            if let Some(subject) = receipt["id"].as_str()
                && let Ok(item) = v.get(subject)
            {
                receipt["current_status"] = item["status"].clone();
            }
            Ok(receipt)
        }
        "history" => {
            get(v, id)?;
            page(args, v.history(id)?)
        }
        "remove_preview" => v.removal_impact(
            id,
            args.get("artifact")
                .map(|_| text(args, "artifact"))
                .transpose()?,
        ),
        "read" => {
            let item = if let Some(row) = args["row"].as_str() {
                Scope::find_observation(scope, v, id, Some(row), |_| true)?
                    .context("row unavailable")?
            } else {
                let mut item = resolve(id)?;
                if text(args, "pointer")?.starts_with("/review") {
                    knowledge::describe(v, &mut item, scope)?;
                }
                item
            };
            let data = item
                .pointer(text(args, "pointer")?)
                .context("unknown pointer")?;
            bytes_page(args, &serde_json::to_vec(data)?)
        }
        "original" => {
            let (meta, bytes) = v.original(id, text(args, "artifact")?)?;
            let mut page = bytes_page(args, &bytes)?;
            page["artifact"] = meta;
            Ok(page)
        }
        "query" => query(v, args, scope, false),
        "reevaluate" => reevaluate::evaluate(v, args, scope),
        _ => bail!("unknown read"),
    }
}

fn read_rows(
    v: &View,
    scope: Option<&Scope>,
    id: &str,
    source: Option<&str>,
    query: &Value,
) -> Result<Vec<Value>> {
    match scope {
        Some(policy) => policy.rows(v, id, source, query),
        None => v.rows(id, source),
    }
}
fn members(args: &Value) -> Result<Vec<String>> {
    let mut ids = vec![text(args, "id")?.to_owned()];
    for other in args["also"].as_array().into_iter().flatten() {
        let name = other.as_str().context("expected recording id")?.to_owned();
        ensure!(
            ids.len() < 64 && !ids.contains(&name),
            "too many or duplicate recordings"
        );
        ids.push(name);
    }
    Ok(ids)
}
fn continuation(args: &Value, fingerprint: &str, q: &mut Value) -> Result<Option<Value>> {
    ensure!(q.get("offset").is_none(), "continue with cursor");
    let Some(s) = args["cursor"].as_str() else {
        return Ok(None);
    };
    ensure!(s.len() < 4096, "invalid cursor");
    let cursor: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(s)?)?;
    ensure!(
        cursor["query"] == fingerprint
            && args
                .get("revision")
                .is_none_or(|v| v == &cursor["revision"]),
        "cursor scope changed, restart without cursor"
    );
    q["offset"] = json!(cursor["offset"].as_u64().context("invalid cursor")?);
    Ok(Some(cursor))
}

fn query(v: &View, args: &Value, scope: Option<&Scope>, freeze: bool) -> Result<Value> {
    let recording = text(args, "id")?;
    let mut query = args.get("query").cloned().unwrap_or(json!({}));
    let fingerprint = digest(&serde_json::to_vec(&(
        v.project,
        members(args)?,
        scope.map(|s| &s.fingerprint),
        &args["source"],
        &args["artifact"],
        &query,
    ))?);
    let token = continuation(args, &fingerprint, &mut query)?;
    let pinned = if let Some(cursor) = token {
        v.at(text(&cursor, "revision")?)?
    } else {
        v.at(&v.revision)?
    };
    let mut rows = vec![];
    let mut subjects = vec![];
    let mut provisional = false;
    for name in members(args)? {
        let item = match scope {
            Some(policy) => policy.item(&pinned, &name)?,
            None => pinned.get(&name)?,
        };
        ensure!(item["kind"] == "recording", "query requires a recording");
        ensure!(
            item["plan"]["rolling"].is_null(),
            "save a rolling interval before analysis"
        );
        provisional |= active(&item["status"]) || item["status"] == "restricted";
        subjects.push(json!({"id":name,"status":item["status"],"summary":item["summary"]}));
        if args.get("artifact").is_some() {
            ensure!(
                members(args)?.len() == 1 && scope.is_none_or(|s| s.whole_item(&name)),
                "original unavailable"
            );
            rows.extend(pinned.artifact_rows(
                &name,
                args["source"].as_str(),
                text(args, "artifact")?,
            )?);
        } else {
            rows.extend(read_rows(
                &pinned,
                scope,
                &name,
                args["source"].as_str(),
                &query,
            )?);
        }
        ensure!(rows.len() <= 500_000, "query work limit exceeded");
    }
    let item = &subjects[0];
    let symbols = query.as_object_mut().and_then(|q| q.remove("symbols"));
    let interpretation = if let Some(ref input) = symbols {
        ensure!(
            query["op"] != "exact_count" && input.as_object().is_some_and(|o| o.len() == 2),
            "symbols requires a debug recording and artifact"
        );
        let owner = text(input, "recording")?;
        let key = text(input, "artifact")?;
        if let Some(scope) = scope {
            ensure!(
                scope.whole_item(owner)
                    && scope.item(&pinned, owner).is_ok()
                    && subjects
                        .iter()
                        .all(|s| s["id"].as_str().is_some_and(|id| scope.whole_item(id))),
                "debug evidence unavailable"
            );
        }
        let (meta, bytes) = pinned.original(owner, key)?;
        let mut report = hunin_analysis::symbolize(&mut rows, text(&meta, "format")?, &bytes)?;
        report["input"] = input.clone();
        report["sha256"] = meta["sha256"].clone();
        Some(report)
    } else {
        None
    };
    let mut result = if query["op"] == "exact_count" {
        ensure!(
            subjects.len() == 1
                && scope.is_none()
                && args.get("source").is_none()
                && args.get("artifact").is_none(),
            "exact count needs complete access to one source"
        );
        delivery::exact_count(&pinned, recording, &rows, &query)?
    } else if freeze {
        hunin_analysis::freeze(&rows, &query)?
    } else {
        query["limit"] = json!(limit(args, query["limit"].as_u64().unwrap_or(100), 1000)?);
        hunin_analysis::query(&rows, &query)?
    };
    if let Some(interpretation) = interpretation {
        result["selection"]["symbols"] = interpretation["input"].clone();
        result["symbolization"] = interpretation;
    }
    let page = result
        .as_object_mut()
        .context("missing result")?
        .remove("rows")
        .unwrap_or(json!([]));
    let next = result["next_offset"].as_u64().map(|n| {
        URL_SAFE_NO_PAD
            .encode(json!({"revision":pinned.revision,"query":fingerprint,"offset":n}).to_string())
    });
    Ok(
        json!({"id":recording,"revision":pinned.revision,"rows":page,"result":result,"cursor":next,"status":item["status"],"summary":item["summary"],"subjects":subjects,"provisional":provisional}),
    )
}

pub fn save(c: &Change, args: &Value) -> Result<Value> {
    let v = c.at(text(args, "revision")?)?;
    let answer = query(&v, args, None, true)?;
    put_selection(c, args, &v.revision, answer)
}

fn put_selection(c: &Change, args: &Value, revision: &str, answer: Value) -> Result<Value> {
    let dependencies = args.get("dependencies").cloned().unwrap_or(json!({}));
    let mut links = members(args)?;
    let mut selection = json!({
        "id":id(),"kind":"selection","title":args["title"],"input":args["id"],"recordings":links,
        "dependencies":dependencies,"source":args["source"],"artifact":args["artifact"],
        "view":revision,"query":args["query"],"method_version":answer["result"]["version"]
    });
    if let Some(owner) = answer["result"]["symbolization"]["input"]["recording"].as_str()
        && !links.iter().any(|id| id == owner)
    {
        links.push(owner.to_owned());
    }
    if let Some(previous) = answer["changes"]["previous"].as_str() {
        links.push(previous.to_owned());
        selection["previous"] = json!(previous);
    }
    selection["links"] = json!(links);
    selection["result"] = answer;
    let item = c.put(selection)?;
    Ok(json!({"status":"saved","id":item["id"]}))
}
