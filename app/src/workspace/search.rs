// Search only the same authorized projection that a subsequent read can open.
use super::*;
use sha2::{Digest, Sha256};

fn locate(value: &Value, needle: &str) -> Option<Value> {
    fn visit(value: &Value, needle: &str, path: &mut String) -> Option<&'static str> {
        match value {
            Value::Object(fields) => {
                for (key, child) in fields {
                    let len = path.len();
                    path.push('/');
                    path.push_str(&key.replace('~', "~0").replace('/', "~1"));
                    if key.to_lowercase().contains(needle) {
                        return Some("key");
                    }
                    if let Some(hit) = visit(child, needle, path) {
                        return Some(hit);
                    }
                    path.truncate(len);
                }
            }
            Value::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    let len = path.len();
                    path.push('/');
                    path.push_str(&i.to_string());
                    if let Some(hit) = visit(child, needle, path) {
                        return Some(hit);
                    }
                    path.truncate(len);
                }
            }
            Value::String(text) => return text.to_lowercase().contains(needle).then_some("value"),
            _ => return value.to_string().contains(needle).then_some("value"),
        }
        None
    }
    let mut pointer = String::new();
    let part = visit(value, needle, &mut pointer)?;
    Some(json!({"pointer":pointer,"part":part}))
}

fn evidence(v: &View, scope: Option<&Scope>, item: &Value, needle: &str) -> Result<Option<Value>> {
    if let Some(hit) = locate(item, needle) {
        return Ok(Some(hit));
    }
    if item["kind"] != "recording" {
        return Ok(None);
    }
    let row = Scope::find_observation(scope, v, text(item, "id")?, None, |r| {
        locate(r, needle).is_some()
    })?;
    let Some(row) = row else { return Ok(None) };
    let mut hit = locate(&row, needle).context("observation match unavailable")?;
    hit["row"] = row["_row"].clone();
    hit["source"] = row["_source"].clone();
    for key in ["_generation", "_artifact", "_revision"] {
        if let Some(value) = row.get(key) {
            hit[key] = value.clone();
        }
    }
    Ok(Some(hit))
}

pub(super) fn status(v: &View, args: &Value, scope: Option<&Scope>) -> Result<Value> {
    let token = args["cursor"]
        .as_str()
        .map(|s| -> Result<Value> {
            ensure!(s.len() < 4096, "invalid search cursor");
            Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(s)?)?)
        })
        .transpose()?;
    let (pinned, offset) = if let Some(cursor) = &token {
        let revision = text(cursor, "revision")?;
        ensure!(
            args.get("offset").is_none() && args.get("revision").is_none_or(|r| r == revision),
            "search cursor differs, restart without cursor"
        );
        (
            v.at(revision)?,
            cursor["offset"].as_u64().context("invalid search cursor")?,
        )
    } else {
        (v.at(&v.revision)?, args["offset"].as_u64().unwrap_or(0))
    };
    let v = &pinned;
    let needle = args["search"].as_str().unwrap_or_default().to_lowercase();
    let active_only = args
        .get("active_only")
        .map(|flag| flag.as_bool().context("expected active_only boolean"))
        .transpose()?
        .unwrap_or(false);
    let limit = limit(args, 100, 1000)? as u64;
    let mut out = json!({"recordings":[],"knowledge":[],"comparisons":[],"selections":[],"investigations":[],
        "experiments":[],"methods":[],"controls":[],"exports":[],"inspections":[],"space":if scope.is_none(){v.space()?}else{Value::Null},
        "revision":v.revision,"scope":if scope.is_none(){"project"}else{"visible evidence only"},
        "search_coverage":"current items at this revision and decoded observations, first match per item. original file contents excluded"});
    let mut total = 0u64;
    let mut identity = Sha256::new();
    serde_json::to_writer(
        &mut identity,
        &(
            v.project,
            &v.revision,
            &needle,
            scope.map(|p| &p.fingerprint),
        ),
    )?;
    if active_only {
        identity.update(b"active_only");
        out["active_only"] = json!(true);
    }
    v.visit_items(|mut item| {
        if let Some(policy) = scope {
            let Ok(filtered) = policy.item(v, text(&item, "id")?) else {
                return Ok(());
            };
            item = filtered;
        }
        // A source-only grant may expose rows without authorizing disclosure
        // of the owner's current status. Filter the authorized projection.
        if active_only
            && (!matches!(item["kind"].as_str(), Some("recording" | "experiment"))
                || !active(&item["status"]))
        {
            return Ok(());
        }
        if matches!(item["kind"].as_str(), Some("selection" | "comparison")) {
            for link in item["links"].as_array().context("missing links")? {
                if v.find(link.as_str().context("invalid link")?)?.is_none() {
                    item.as_object_mut().unwrap().remove("result");
                    item["unavailable"] = json!(true);
                    break;
                }
            }
        }
        let on_page = total >= offset && total - offset < limit;
        if !needle.is_empty() || on_page {
            knowledge::describe(v, &mut item, scope)?;
        }
        if !needle.is_empty() {
            let Some(hit) = evidence(v, scope, &item, &needle)? else {
                return Ok(());
            };
            item["matched"] = json!(if hit["row"].is_string() {
                "observation"
            } else {
                "item"
            });
            item["match"] = hit;
        }
        // A removal can change even a pinned view. Do not apply old ordinals
        // to a different visible set.
        serde_json::to_writer(
            &mut identity,
            &(&item["id"], &item["version"], &item["match"]),
        )?;
        total += 1;
        if !on_page {
            return Ok(());
        }
        if let Some(obj) = item.as_object_mut() {
            for key in ["result", "trials", "original_indices", "historical"] {
                obj.remove(key);
            }
        }
        let group = if item["kind"] == "knowledge" {
            "knowledge".to_owned()
        } else {
            format!("{}s", text(&item, "kind")?)
        };
        out[group]
            .as_array_mut()
            .context("invalid item type")?
            .push(item);
        Ok(())
    })?;
    let fingerprint = format!("{:x}", identity.finalize());
    ensure!(
        token.is_none_or(|c| c["query"] == fingerprint),
        "search scope or evidence changed, restart without cursor"
    );
    ensure!(offset <= total, "invalid offset");
    let end = offset.saturating_add(limit);
    out["total"] = json!(total);
    out["next_offset"] = json!((end < total).then_some(end));
    out["cursor"] =
        json!(
            (end < total).then(|| URL_SAFE_NO_PAD.encode(
                json!({"query":fingerprint,"revision":v.revision,"offset":end}).to_string()
            ))
        );
    Ok(out)
}
