use super::*;
use crate::access::Scope;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hunin_project::{Change, MAX_BYTES, View, digest, id, key};
use std::{fs, io::Read};

pub fn file(input: &Value) -> Result<Vec<u8>> {
    let file = fs::File::open(text(input, "path")?)?;
    ensure!(file.metadata()?.is_file(), "input must be a regular file");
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

pub fn inspect(args: &Value) -> Result<Value> {
    let bytes = file(args)?;
    let rows = hunin_analysis::decode(text(args, "format")?, &bytes)?;
    let mut q = args.get("query").cloned().unwrap_or(json!({}));
    q["limit"] = json!(limit(args, 100, 1000)?);
    Ok(
        json!({"sha256":digest(&bytes),"size":bytes.len(),"temporary":true,"result":hunin_analysis::query(&rows,&q)?}),
    )
}

pub fn artifact(
    c: &Change,
    recording: &str,
    source: &str,
    format: &str,
    bytes: &[u8],
) -> Result<Value> {
    let mut metadata = c.retain(recording, source, format, bytes)?;
    match hunin_analysis::decode(format, bytes) {
        Ok(rows) => {
            metadata["delivery"] = c.publish(
                recording,
                source,
                recording,
                &id(),
                &rows,
                metadata["id"].as_str(),
            )?;
            metadata["interpretation"] = json!(if rows.iter().any(|r| r["lost"] == true) {
                "partial"
            } else {
                "complete"
            });
            if metadata["interpretation"] == "partial" {
                metadata["reason"] = json!("profile reports sample loss");
            }
        }
        Err(e) => {
            metadata["interpretation"] = json!("unavailable");
            metadata["reason"] = json!(format!("{e:#}"));
        }
    }
    Ok(metadata)
}

pub fn import(c: &Change, args: &Value) -> Result<Value> {
    let bytes = file(args)?;
    let recording = id();
    let format = text(args, "format")?;
    let mut data=c.put(json!({"kind":"recording","id":recording,"title":args["title"],"status":"active","origin":"import","format":format}))?;
    let original = artifact(c, &recording, "import", format, &bytes)?;
    data["status"] = json!(if original["interpretation"] == "complete" {
        "complete"
    } else {
        "partial"
    });
    data["summary"] = json!({"original":original,"coverage":"unknown","provenance":"imported"});
    c.put(data.clone())?;
    Ok(json!({"id":recording,"status":data["status"],"original":original}))
}

pub fn contribute(c: &Change, args: &Value) -> Result<Value> {
    let source = key(text(args, "source")?)?;
    let generation = args["generation"].as_str();
    let mut item = if let Some(existing) = args["id"].as_str() {
        let stored = c.get(existing)?;
        ensure!(
            stored["origin"] == "external"
                && stored["source"] == source
                && generation.is_none_or(|g| stored["generation"] == g),
            "source binding differs"
        );
        stored
    } else {
        let recording = id();
        c.put(json!({"kind":"recording","id":recording,"title":args["title"],"source":source,"status":"active","origin":"external","generation":generation.unwrap_or(&recording)}))?
    };
    let recording = text(&item, "id")?.to_owned();
    let delivery = args["delivery"].as_str().unwrap_or(text(args, "request")?);
    let rows = args["rows"].as_array().context("missing rows")?;
    let receipt = c.publish(
        &recording,
        source,
        text(&item, "generation")?,
        delivery,
        rows,
        None,
    )?;
    if receipt["revision"] == c.revision {
        if args["close"].as_bool().unwrap_or(true) {
            item["status"] = json!("complete");
        }
        item["summary"] = json!({"coverage":"unknown","last_delivery":receipt,"provenance":"participant supplied"});
        c.put(item.clone())?;
    }
    Ok(json!({"id":recording,"status":item["status"],"delivery":receipt}))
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
        Some("active" | "accepted" | "pending" | "running")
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
        Some(policy) => policy.item(v, id),
        None => get(v, id),
    };
    let id = args["id"].as_str().unwrap_or_default();
    match op {
        "compare_saved" => comparisons::read(v, args, scope),
        "status" => {
            let mut out = json!({"recordings":[],"comparisons":[],"selections":[],"investigations":[],"experiments":[],"controls":[],"exports":[],"space":if scope.is_none(){v.space()?}else{Value::Null}});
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
                if !search.is_empty() && !item.to_string().to_lowercase().contains(&search) {
                    if item["kind"] != "recording"
                        || !read_rows(v, scope, text(&item, "id")?, None)?
                            .iter()
                            .any(|r| r.to_string().to_lowercase().contains(&search))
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
                let group = format!("{}s", text(item, "kind")?);
                out[&group]
                    .as_array_mut()
                    .context("invalid item type")?
                    .push(item.clone());
            }
            out["total"] = p["total"].clone();
            out["next_offset"] = p["next_offset"].clone();
            Ok(out)
        }
        "get" | "wait" => resolve(id),
        "relevance" => {
            let item = resolve(id)?;
            ensure!(item["kind"] == "selection", "select a saved answer");
            let mut report = hunin_analysis::relevance(
                &item["dependencies"],
                &args["current"],
                scope.is_none(),
            )?;
            report["purpose"] = args["purpose"].clone();
            report["target"] = args["target"].clone();
            report["basis"] = json!("declared dependencies only");
            report["view"] = item["view"].clone();
            Ok(report)
        }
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
                read_rows(v, scope, id, None)?
                    .into_iter()
                    .find(|r| r["_row"] == row)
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
) -> Result<Vec<Value>> {
    match scope {
        Some(policy) => policy.rows(v, id, source),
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
fn query(v: &View, args: &Value, scope: Option<&Scope>, freeze: bool) -> Result<Value> {
    let recording = text(args, "id")?;
    let mut query = args.get("query").cloned().unwrap_or(json!({}));
    ensure!(query.get("offset").is_none(), "continue with cursor");
    let fingerprint = digest(&serde_json::to_vec(&(
        v.project,
        members(args)?,
        scope.map(|s| &s.fingerprint),
        &args["source"],
        &query,
    ))?);
    let token = args["cursor"]
        .as_str()
        .map(|s| -> Result<Value> {
            ensure!(s.len() < 4096, "invalid cursor");
            Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(s)?)?)
        })
        .transpose()?;
    let pinned = if let Some(ref cursor) = token {
        ensure!(
            cursor["query"] == fingerprint
                && args
                    .get("revision")
                    .is_none_or(|x| x == &cursor["revision"]),
            "cursor scope changed"
        );
        query["offset"] = json!(cursor["offset"].as_u64().context("invalid cursor")?);
        v.at(text(cursor, "revision")?)?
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
        rows.extend(read_rows(&pinned, scope, &name, args["source"].as_str())?);
        ensure!(rows.len() <= 500_000, "query work limit exceeded");
    }
    let item = &subjects[0];
    let mut result = if freeze {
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
    let dependencies = args.get("dependencies").cloned().unwrap_or(json!({}));
    let item=c.put(json!({"id":id(),"kind":"selection","title":args["title"],"links":members(args)?,"input":args["id"],"dependencies":dependencies,"source":args["source"],"view":v.revision,"query":args["query"],"method_version":1,"result":answer}))?;
    Ok(json!({"status":"saved","id":item["id"]}))
}

pub fn investigate(c: &Change, args: &Value) -> Result<Value> {
    let mut item = if let Some(target) = args["id"].as_str() {
        let prev = c.get(target)?;
        ensure!(
            prev["kind"] == "investigation" && prev["version"] == args["expected_version"],
            "investigation version changed"
        );
        prev
    } else {
        json!({"kind":"investigation","id":id(),"links":[]})
    };
    for key in ["title", "links", "notes", "entries"] {
        if let Some(v) = args.get(key) {
            item[key] = v.clone();
        }
    }
    let links = item["links"].as_array().context("missing links")?;
    let mut versions = json!({});
    for link in links {
        let key = link.as_str().context("invalid link")?;
        versions[key] = c.get(key)?["version"].clone();
    }
    item["versions"] = versions;
    let saved = c.put(item)?;
    Ok(json!({"status":"saved","id":saved["id"],"version":saved["version"]}))
}
