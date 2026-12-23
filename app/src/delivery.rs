//! An external producer can declare exactly which batches finish an interval.
//! Its assertion about collection is attributed, not independently certified.
//! Receipt coverage is computed from the current project view.
use super::*;
use hunin_project::{Change, View, id, key};
use std::collections::BTreeMap;

const MAX_BATCHES: u64 = 10000;
fn declaration(value: &Value) -> Result<()> {
    for k in ["name", "target", "clock"] {
        key(text(value, k)?)?;
    }
    let count = value["batches"].as_u64().context("missing batch count")?;
    ensure!(count <= MAX_BATCHES, "batch count too large");
    let start = value["start_ns"].as_u64().context("missing start_ns")?;
    let end = value["end_ns"].as_u64().context("missing end_ns")?;
    ensure!(
        end > start && value["method"] == "exact" && value["collection"] == "complete",
        "expected exact collection over nonempty [start_ns,end_ns)"
    );
    Ok(())
}

pub fn contribute(c: &Change, args: &Value) -> Result<Value> {
    let source = key(text(args, "source")?)?;
    let generation = args["generation"].as_str();
    let mut item = if let Some(existing) = args["id"].as_str() {
        ensure!(
            args.get("late_for").is_none(),
            "late contributions require a separate recording"
        );
        let stored = c.get(existing)?;
        ensure!(
            stored["origin"] == "external"
                && stored["source"] == source
                && generation.is_none_or(|g| stored["generation"] == g),
            "source binding differs"
        );
        stored
    } else {
        let mut links = vec![];
        if let Some(prior) = args["late_for"].as_str() {
            let before = c.get(prior)?;
            ensure!(
                before["kind"] == "recording" && !workspace::active(&before["status"]),
                "expected an ended recording"
            );
            links.push(prior);
        }
        let recording = id();
        c.put(json!({"kind":"recording","id":recording,"title":args["title"],"source":source,"status":"active","origin":"external","generation":generation.unwrap_or(&recording),"links":links,"late_for":args["late_for"]}))?
    };
    let recording = text(&item, "id")?.to_owned();
    let delivery = args["delivery"].as_str().unwrap_or(text(args, "request")?);
    let rows = args["rows"].as_array().context("missing rows")?;
    let close = args["close"].as_bool().unwrap_or(true);
    let meta = json!({"sequence":args["sequence"],"loss":args["loss"],"completion":args["completion"],"close":close});
    if let Some(done) = args.get("completion") {
        declaration(done)?;
    }
    if let Some(n) = args.get("sequence") {
        ensure!(
            n.as_u64().is_some_and(|n| n < MAX_BATCHES),
            "sequence must be 0..9999"
        );
    }
    let mut receipt = c.publish(
        &recording,
        source,
        text(&item, "generation")?,
        delivery,
        rows,
        None,
    )?;
    if receipt["revision"] == c.revision {
        receipt["descriptor"] = meta;
        c.describe_delivery(&receipt)?;
        let receipts = c.deliveries(&recording, source)?;
        let state = ledger(&receipts, None)?;
        if close {
            item["status"] = json!(if state["delivery"] == "partial" {
                "partial"
            } else {
                "complete"
            });
        }
        item["summary"] = json!({"coverage":"unknown","last_delivery":receipt,"provenance":"participant supplied","batches":state});
        c.put(item.clone())?;
    } else {
        ensure!(
            receipt["descriptor"] == meta,
            "conflicting delivery metadata"
        );
    }
    Ok(json!({"id":recording,"status":item["status"],"delivery":receipt}))
}

fn ledger(receipts: &[Value], expected: Option<u64>) -> Result<Value> {
    let mut batches = BTreeMap::new();
    let mut losses = vec![];
    let mut unspecified = false;
    for r in receipts {
        let meta = &r["descriptor"];
        if let Some(n) = meta["sequence"].as_u64() {
            ensure!(
                batches.insert(n, &r["delivery"]).is_none(),
                "sequence already delivered with a different key"
            );
        } else if r["rows"] != 0 {
            unspecified = true;
        }
        if meta["loss"].is_object() {
            losses.push(json!({"delivery":r["delivery"],"loss":meta["loss"]}));
        }
    }
    let end = expected.unwrap_or_else(|| batches.keys().last().map_or(0, |x| x + 1));
    let missing = (0..end)
        .filter(|n| !batches.contains_key(n))
        .collect::<Vec<_>>();
    let status = if !losses.is_empty() || !missing.is_empty() {
        "partial"
    } else if expected.is_none() || unspecified {
        "unknown"
    } else {
        "complete"
    };
    Ok(
        json!({"received":receipts.len(),"sequenced":batches.len(),"expected":expected,"missing":missing,"losses":losses,"delivery":status}),
    )
}

pub fn exact_count(v: &View, recording: &str, rows: &[Value], query: &Value) -> Result<Value> {
    for field in query.as_object().context("invalid query")?.keys() {
        ensure!(
            matches!(field.as_str(), "op" | "completion" | "limit"),
            "exact_count requires one declared population"
        );
    }
    let item = v.get(recording)?;
    ensure!(
        item["origin"] == "external",
        "an external completion declaration is required"
    );
    let source = text(&item, "source")?;
    let receipts = v.deliveries(recording, source)?;
    let key = text(query, "completion")?;
    let message = receipts
        .iter()
        .find(|r| r["delivery"] == key)
        .context("unknown completion")?;
    let scope = &message["descriptor"]["completion"];
    declaration(scope)?;
    let expected = scope["batches"].as_u64().unwrap();
    let mut coverage = ledger(&receipts, Some(expected))?;
    let sequences = receipts
        .iter()
        .map(|r| {
            (
                r["delivery"].as_str().unwrap(),
                r["descriptor"]["sequence"].as_u64(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let (start, end) = (
        scope["start_ns"].as_u64().unwrap(),
        scope["end_ns"].as_u64().unwrap(),
    );
    let membership = |row: &Value| -> Option<bool> {
        let mut known = true;
        for field in ["name", "target", "clock"] {
            match row[field].as_str() {
                Some(value) if !value.is_empty() => {
                    if scope[field] != value {
                        return Some(false);
                    }
                }
                _ => known = false,
            }
        }
        match row["time_ns"].as_u64() {
            Some(t) if !(start..end).contains(&t) => Some(false),
            Some(_) if known => Some(true),
            _ => None,
        }
    };
    let mut selected = vec![];
    let mut origins = BTreeMap::new();
    let mut unresolved = false;
    for row in rows {
        match membership(row) {
            Some(false) => continue,
            None => {
                unresolved = true;
                continue;
            }
            Some(true) => {}
        }
        if let Some(origin) = row["_origin"].as_str() {
            origins.insert(origin, row);
        } else {
            unresolved = true;
        }
        if !matches!(sequences.get(text(row,"_delivery")?),Some(Some(n)) if *n<expected)
            || row["lost"] == true
            || row["complete"] == false
            || row["valid"] == false
            || row.get("method").is_some_and(|m| m != "exact")
            || row.get("coverage").is_some_and(|c| c != "complete")
            || row.get("collection").is_some_and(|c| c != "complete")
        {
            unresolved = true;
        }
        selected.push(row.clone());
    }
    // A contradictory report can change the very fields used to select
    // membership. Include it in conflict detection even outside the interval.
    for row in rows {
        if row["_origin"]
            .as_str()
            .is_some_and(|o| origins.contains_key(o))
            && membership(row) != Some(true)
        {
            unresolved = true;
        }
    }
    // Closure fixes membership. A later report can contradict it but cannot
    // add members to the closed recording or change an earlier view.
    for id in v.dependents(recording)? {
        let late = v.get(&id)?;
        if late["late_for"] != recording || late["source"] != source {
            continue;
        }
        if v.rows(&id, Some(source))?.iter().any(|row| {
            match row["_origin"].as_str().and_then(|o| origins.get(o)) {
                Some(original) => !hunin_analysis::same_report(original, row),
                None => membership(row) != Some(false),
            }
        }) {
            coverage["late_conflict"] = json!(true);
            unresolved = true;
            break;
        }
    }
    let mut result =
        hunin_analysis::freeze(&selected, &json!({"op":"count","population":"events"}))?;
    let conflicts = result["conflicts"]
        .as_array()
        .is_some_and(|a| !a.is_empty());
    let supported = coverage["delivery"] == "complete" && !unresolved && !conflicts;
    coverage["collection"] = scope["collection"].clone();
    coverage["basis"] =
        json!("participant declared exact collection, project verified batch membership");
    coverage["declaration"] = message.clone();
    coverage["contradicted_or_unresolved"] = json!(unresolved || conflicts);
    result["op"] = json!("exact_count");
    result["coverage"] = coverage;
    result["exact"] = json!(supported);
    result["rows"] = if supported {
        json!([{"count":origins.len()}])
    } else {
        json!([])
    };
    if !supported {
        result["reason"] = json!("delivery, identity or collection evidence incomplete");
    }
    Ok(result)
}
