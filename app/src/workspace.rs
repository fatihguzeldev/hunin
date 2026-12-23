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
        let missing: Vec<_> = links
            .iter()
            .filter(|target| v.get(target.as_str().unwrap_or_default()).is_err())
            .cloned()
            .collect();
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
        "status" => {
            let mut out = json!({"recordings":[],"knowledge":[],"comparisons":[],"selections":[],"investigations":[],"experiments":[],"methods":[],"controls":[],"exports":[],"space":if scope.is_none(){v.space()?}else{Value::Null}});
            let search = args["search"].as_str().unwrap_or_default().to_lowercase();
            let mut matching = vec![];
            for mut item in v.list()? {
                if let Some(policy) = scope {
                    let Ok(filtered) = policy.item(v, text(&item, "id")?) else {
                        continue;
                    };
                    item = filtered;
                }
                if matches!(item["kind"].as_str(), Some("selection" | "comparison"))
                    && item["links"]
                        .as_array()
                        .context("missing links")?
                        .iter()
                        .any(|link| v.get(link.as_str().unwrap_or_default()).is_err())
                {
                    item.as_object_mut().unwrap().remove("result");
                    item["unavailable"] = json!(true);
                }
                knowledge::describe(v, &mut item, scope)?;
                if !search.is_empty() && !item.to_string().to_lowercase().contains(&search) {
                    if item["kind"] != "recording"
                        || Scope::find_observation(scope, v, text(&item, "id")?, None, |r| {
                            r.to_string().to_lowercase().contains(&search)
                        })?
                        .is_none()
                    {
                        continue;
                    }
                    item["matched"] = json!("observation");
                }
                if let Some(obj) = item.as_object_mut() {
                    obj.remove("result");
                    obj.remove("trials");
                }
                matching.push(item);
            }
            let p = page(args, matching)?;
            for item in p["items"].as_array().unwrap() {
                let group = if item["kind"] == "knowledge" {
                    "knowledge".to_owned()
                } else {
                    format!("{}s", text(item, "kind")?)
                };
                out[&group]
                    .as_array_mut()
                    .context("invalid item type")?
                    .push(item.clone());
            }
            out["total"] = p["total"].clone();
            out["next_offset"] = p["next_offset"].clone();
            Ok(out)
        }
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
        "remove_preview" => v.impact(id),
        "read" => {
            let item = if let Some(row) = args["row"].as_str() {
                Scope::find_observation(scope, v, id, Some(row), |_| true)?
                    .context("row unavailable")?
            } else {
                resolve(id)?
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
    let item=c.put(json!({"id":id(),"kind":"selection","title":args["title"],"links":members(args)?,"input":args["id"],"dependencies":dependencies,"source":args["source"],"artifact":args["artifact"],"view":revision,"query":args["query"],"method_version":1,"result":answer}))?;
    Ok(json!({"status":"saved","id":item["id"]}))
}
