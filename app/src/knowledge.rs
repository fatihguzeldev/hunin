//! Participant contributions are ordinary project items. A link cites a
//! version. Reading its present condition never rewrites that citation.
use super::*;
use crate::access::Scope;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hunin_project::{Change, View, digest, id};
use std::collections::{BTreeMap, BTreeSet};

pub fn investigate(c: &Change, args: &Value) -> Result<Value> {
    edit(c, args, "investigation")
}

pub fn write(c: &Change, args: &Value) -> Result<Value> {
    edit(c, args, "knowledge")
}

fn edit(c: &Change, args: &Value, kind: &str) -> Result<Value> {
    let mut item = if let Some(target) = args["id"].as_str() {
        let prev = c.get(target)?;
        ensure!(prev["kind"] == kind, "expected {kind}");
        ensure!(
            prev["version"] == args["expected_version"],
            "{kind} version changed, review both before retrying: {}",
            json!({"current":prev,"proposed":args})
        );
        if kind == "knowledge" {
            ensure!(
                !text(args, "reason")?.trim().is_empty(),
                "give a reason for this revision"
            );
        }
        prev
    } else {
        ensure!(
            args.get("expected_version").is_none(),
            "expected_version requires id"
        );
        json!({"kind":kind,"id":id(),"links":[],"versions":{}})
    };
    for key in [
        "title",
        "links",
        "notes",
        "entries",
        "category",
        "details",
        "dependencies",
        "state",
        "resolution",
    ] {
        if let Some(value) = args.get(key) {
            item[key] = value.clone();
        }
    }
    ensure!(!text(&item, "title")?.trim().is_empty(), "empty title");
    // No verified identity is available from these transports. Do not
    // attribute an anonymous edit to the previous author.
    item["author"] = args["author"].clone();
    item["author_verified"] = json!(false);
    item["reason"] = args["reason"].clone();
    let links = item["links"].as_array().context("expected links")?;
    let mut versions = json!({});
    let mut evidence = false;
    for link in links {
        let target = link.as_str().context("invalid link")?;
        ensure!(versions.get(target).is_none(), "duplicate link");
        let cited = args["versions"]
            .get(target)
            .or_else(|| item["versions"].get(target));
        let premise = if let Some(version) = cited {
            let prev = c
                .at(version.as_str().context("invalid citation")?)?
                .get(target)?;
            ensure!(
                &prev["version"] == version,
                "expected an exact item version"
            );
            prev
        } else {
            c.get(target)?
        };
        evidence |= matches!(
            premise["kind"].as_str(),
            Some("recording" | "selection" | "comparison" | "experiment")
        );
        versions[target] = premise["version"].clone();
    }
    if let Some(keys) = args["versions"].as_object() {
        ensure!(
            keys.keys().all(|k| versions.get(k).is_some()),
            "citation must be a link"
        );
    }
    if kind == "knowledge" {
        let category = text(&item, "category")?;
        ensure!(
            matches!(
                category,
                "question"
                    | "hypothesis"
                    | "context"
                    | "requirement"
                    | "method"
                    | "finding"
                    | "decision"
                    | "answer"
                    | "assessment"
                    | "disagreement"
                    | "correction"
            ),
            "unknown contribution category"
        );
        let disagreement = category == "disagreement";
        if disagreement || category == "correction" {
            ensure!(!links.is_empty(), "name the contested premises");
        }
        let selected = item["state"].clone();
        let state = selected
            .as_str()
            .unwrap_or(if disagreement { "disputed" } else { "current" });
        ensure!(
            matches!(
                state,
                "current" | "disputed" | "withdrawn" | "corrected" | "resolved"
            ),
            "unknown contribution state"
        );
        ensure!(
            !disagreement || matches!(state, "disputed" | "resolved" | "withdrawn"),
            "a disagreement must be disputed, resolved or withdrawn"
        );
        if state == "resolved" {
            let alternatives = item["resolution"]
                .as_array()
                .context("name the reviewed alternatives")?;
            ensure!(
                !alternatives.is_empty() && alternatives.iter().all(|a| links.contains(a)),
                "link the reviewed alternatives"
            );
            ensure!(
                !text(args, "reason")?.trim().is_empty(),
                "give a reason for the resolution"
            );
        } else {
            ensure!(
                args.get("resolution").is_none(),
                "only a resolution can name reviewed alternatives"
            );
        }
        if category == "finding" && !evidence {
            item["category"] = json!("hypothesis");
        }
        item["state"] = json!(state);
        if item["state"] != "resolved" {
            item.as_object_mut().unwrap().remove("resolution");
        }
    }
    item["versions"] = versions;
    let saved = c.put(item)?;
    Ok(
        json!({"status":"saved","id":saved["id"],"version":saved["version"],"category":saved["category"]}),
    )
}

fn visible(v: &View, scope: Option<&Scope>, id: &str) -> Result<Value> {
    match scope {
        Some(policy) => policy.item(v, id),
        None => v.get(id),
    }
}

fn summary(item: &Value) -> Value {
    let mut result = json!({});
    for key in [
        "id",
        "kind",
        "version",
        "title",
        "category",
        "state",
        "status",
        "reason",
        "author",
        "author_verified",
        "resolution",
    ] {
        if let Some(value) = item.get(key) {
            result[key] = value.clone();
        }
    }
    result
}

// Saved answers cite the entire computation view. A contribution explicitly
// cites each premise, which may come from a different project revision.
fn citation(v: &View, item: &Value, target: &str) -> Result<Value> {
    if let Some(version) = item["versions"].get(target) {
        return Ok(version.clone());
    }
    if let Some(view) = item["view"].as_str() {
        return Ok(v.at(view)?.get(target)?["version"].clone());
    }
    Ok(Value::Null)
}

fn incoming(v: &View, scope: Option<&Scope>, id: &str) -> Result<Vec<Value>> {
    let mut items = vec![];
    for name in v.dependents(id)? {
        if let Ok(item) = visible(v, scope, &name) {
            items.push(item);
        }
    }
    Ok(items)
}

fn related(v: &View, scope: Option<&Scope>, id: &str) -> Result<Vec<Value>> {
    let item = visible(v, scope, id)?;
    let mut rows = vec![];
    for link in item["links"].as_array().into_iter().flatten() {
        let target = link.as_str().context("invalid link")?;
        let other = match visible(v, scope, target) {
            Ok(other) => summary(&other),
            Err(_) if scope.is_none() => json!({"id":target,"status":"unavailable"}),
            Err(_) => continue,
        };
        rows.push(json!({"direction":"outgoing","item":other,"cited_version":citation(v,&item,target).ok()}));
    }
    for other in incoming(v, scope, id)? {
        rows.push(json!({"direction":"incoming","item":summary(&other),"cited_version":citation(v,&other,id).ok()}));
    }
    Ok(rows)
}

fn review(
    v: &View,
    item: &Value,
    scope: Option<&Scope>,
    assessment: Option<&Value>,
) -> Result<Value> {
    let mut pending = vec![(item.clone(), true)];
    let mut seen = BTreeSet::new();
    let mut issues = vec![];
    let mut premises = vec![];
    while let Some((subject, current)) = pending.pop() {
        let id = text(&subject, "id")?;
        if !seen.insert((id.to_owned(), text(&subject, "version")?.to_owned())) {
            continue;
        }
        if let Some(args) = assessment
            && scope.is_none()
            && item["id"] != id
            && subject["dependencies"]
                .as_object()
                .is_some_and(|m| !m.is_empty())
        {
            let explicit = args["premises"].get(id);
            let current = if let Some(facts) = explicit {
                facts.clone()
            } else {
                let mut facts = json!({});
                for key in subject["dependencies"].as_object().unwrap().keys() {
                    facts[key] = args["current"][key].clone();
                }
                facts
            };
            let check = hunin_analysis::relevance(&subject["dependencies"], &current, true)?;
            if check["assessment"] != "supported" {
                issues.push(json!({"issue":"premise dependencies","id":id,"version":subject["version"],"assessment":check["assessment"]}));
            }
            premises.push(json!({"id":id,"version":subject["version"],"facts":check}));
        }
        for link in subject["links"].as_array().into_iter().flatten() {
            let target = link.as_str().context("invalid link")?;
            match visible(v, scope, target) {
                Ok(other) => {
                    let cited = citation(v, &subject, target)?;
                    if let Some(version) = cited.as_str()
                        && cited != other["version"]
                    {
                        issues.push(json!({"issue":"changed premise","id":id,"version":subject["version"],"cited_version":cited,"item":summary(&other)}));
                        // A newer premise can drop an earlier citation. It
                        // still matters to the decision that used it.
                        if matches!(other["kind"].as_str(), Some("knowledge" | "investigation"))
                            && let Ok(earlier) = visible(&v.at(version)?, scope, target)
                        {
                            pending.push((earlier, false));
                        }
                    }
                    pending.push((other, true));
                }
                Err(_) if scope.is_none() => {
                    issues.push(json!({"issue":"unavailable","id":target}))
                }
                Err(_) => bail!("item unavailable"),
            }
        }
        if !current {
            continue;
        }
        if matches!(subject["state"].as_str(), Some("disputed" | "withdrawn")) {
            issues.push(json!({"issue":subject["state"],"item":summary(&subject)}));
        }
        if subject["category"] == "hypothesis"
            || (subject["category"] == "decision"
                && subject["links"].as_array().is_none_or(Vec::is_empty))
        {
            issues.push(json!({"issue":"unverified premise","item":summary(&subject)}));
        }
        if matches!(
            subject["kind"].as_str(),
            Some("recording" | "experiment" | "control" | "export")
        ) && subject["status"] != "complete"
        {
            issues.push(json!({"issue":"outcome","item":summary(&subject)}));
        }
        if subject["kind"] == "recording" {
            if scope.is_none_or(|s| s.whole_item(id)) {
                for original in v
                    .originals(id)?
                    .into_iter()
                    .filter(|m| m.get("removed_at").is_some())
                {
                    issues.push(json!({"issue":"original removed","id":id,"artifact":original["id"],
                      "removed_at":original["removed_at"],"sha256":original["sha256"],"retained":"published observations and saved results"}));
                }
            }
            let checks = subject["summary"]["checks"].as_array();
            if checks.is_none_or(|c| c.is_empty()) {
                issues.push(json!({"issue":"missing checks","id":id}));
            }
            for check in checks.into_iter().flatten().filter(|c| c["passed"] != true) {
                issues.push(json!({"issue":"check","id":id,"check":check}));
            }
        }
        for other in incoming(v, scope, id)? {
            if other["kind"] == "knowledge"
                && (other["category"] == "disagreement" && other["state"] == "disputed"
                    || other["category"] == "correction"
                        && other["state"] != "withdrawn"
                        && other["state"] != "resolved")
            {
                issues.push(json!({"issue":other["category"],"id":id,"item":summary(&other)}));
            }
        }
    }
    let mut result = json!({"scope":if scope.is_none() {"linked evidence"} else {"visible evidence only"},"issues":issues});
    if !premises.is_empty() {
        result["premises"] = json!(premises);
    }
    Ok(result)
}

pub fn describe(v: &View, item: &mut Value, scope: Option<&Scope>) -> Result<()> {
    if item["kind"] == "recording"
        && item["summary"]["original"].is_object()
        && scope.is_none_or(|s| item["id"].as_str().is_some_and(|id| s.whole_item(id)))
        && let Some(original) = v
            .originals(text(item, "id")?)?
            .into_iter()
            .find(|o| o["id"] == item["summary"]["original"]["id"] && o.get("removed_at").is_some())
    {
        item["summary"]["original"]["removed_at"] = original["removed_at"].clone();
    }
    if matches!(
        item["kind"].as_str(),
        Some("knowledge" | "investigation" | "selection" | "comparison")
    ) {
        item["review"] = review(v, item, scope, None)?;
    }
    Ok(())
}

fn relevance(v: &View, args: &Value, scope: Option<&Scope>) -> Result<Value> {
    let item = visible(v, scope, text(args, "id")?)?;
    ensure!(
        matches!(
            item["kind"].as_str(),
            Some("selection" | "comparison" | "knowledge" | "investigation")
        ),
        "select a saved answer or contribution"
    );
    for field in ["purpose", "target"] {
        ensure!(!text(args, field)?.trim().is_empty(), "specify {field}");
    }
    let dependencies = item.get("dependencies").cloned().unwrap_or(json!({}));
    let purpose = text(args, "purpose")?.trim();
    let required = args["required"].as_array().map_or(&[][..], Vec::as_slice);
    let mut report = hunin_analysis::applicability(
        &dependencies,
        &args["current"],
        scope.is_none(),
        purpose,
        required,
    )?;
    let review = review(v, &item, scope, Some(args))?;
    if scope.is_none() {
        report["question"] = json!({"purpose":purpose,"target":args["target"],"required":args["required"],"premises":args["premises"]});
        report["declared"] = dependencies;
        report["current"] = args["current"].clone();
        report["rule_version"] = json!(1);
    }
    if report["assessment"] == "supported"
        && review["issues"].as_array().is_some_and(|a| !a.is_empty())
    {
        report["assessment"] = json!("inconclusive");
        report["reason"] = json!("linked evidence requires review");
    }
    report["review"] = review;
    report["basis"] = json!("declared dependencies and linked project evidence");
    report["purpose"] = args["purpose"].clone();
    report["target"] = args["target"].clone();
    report["view"] = item["view"].clone();
    report["item"] = summary(&item);
    Ok(report)
}

// Changes are ordered by publication, independent of possibly unrelated
// acquisition clocks. Removed items leave a notice in place of their history.
fn changes(v: &View, scope: Option<&Scope>, args: &Value) -> Result<Vec<Value>> {
    let from = text(args, "from")?;
    let order: BTreeMap<String, usize> = v
        .revisions_since(from)
        .context("starting view unavailable, open a new project view")?
        .into_iter()
        .enumerate()
        .map(|(i, token)| (token, i))
        .collect();
    let filter = args["id"].as_str();
    let mut events = vec![];
    for receipt in v.removals_since(from, filter)? {
        let id = text(&receipt, "id")?;
        if scope.is_some_and(|policy| !policy.removal_visible(id)) {
            continue;
        }
        let token = text(&receipt, "revision")?;
        let mut event = json!({"kind":"removal","id":id,"status":"removed","revision":token});
        if let Some(artifact) = receipt.get("artifact") {
            event["artifact"] = artifact.clone();
            event["retained"] = receipt["retained"].clone();
        }
        if scope.is_none() {
            event["affected"] = receipt["affected"].clone();
        }
        events.push((order[token], event));
    }
    let items = if filter.is_some() && events.iter().any(|(_, e)| e.get("artifact").is_none()) {
        vec![]
    } else if let Some(id) = filter {
        vec![visible(v, scope, id)?]
    } else {
        v.list()?
    };
    for item in items {
        let id = text(&item, "id")?;
        let Ok(current) = visible(v, scope, id) else {
            continue;
        };
        if current["status"] != "restricted" {
            for version in v.history(id)? {
                let token = text(&version, "version")?;
                let Some(&rank) = order.get(token) else { break };
                if let Some(policy) = scope
                    && policy.item(&v.at(token)?, id).is_err()
                {
                    continue;
                }
                let mut event = summary(&version);
                event["revision"] = json!(token);
                for key in [
                    "links",
                    "versions",
                    "action",
                    "outcome",
                    "cleanup",
                    "admission",
                    "next",
                    "trial",
                    "step",
                    "warmup",
                ] {
                    if let Some(value) = version.get(key) {
                        event[key] = value.clone();
                    }
                }
                for key in ["checks", "sources", "cleanup"] {
                    if let Some(value) = version["summary"].get(key) {
                        event[key] = value.clone();
                    }
                }
                events.push((rank, event));
            }
        }
        if current["kind"] != "recording" || !current["plan"]["rolling"].is_null() {
            continue;
        }
        if current["status"] != "restricted" {
            for original in v.originals(id)? {
                if let Some(&rank) = order.get(text(&original, "revision")?) {
                    events.push((rank,json!({"kind":"original","revision":original["revision"],"id":id,"artifact":original})));
                }
            }
        }
        let rows = match scope {
            Some(policy) => policy.rows_since(v, id, None, from)?,
            None => v.rows_since(id, None, from)?,
        };
        for row in rows {
            let Some(&rank) = order.get(text(&row, "_revision")?) else {
                continue;
            };
            let mut event = json!({"kind":"observation","id":id,"revision":row["_revision"],"row":row["_row"],"source":row["_source"]});
            for key in [
                "time_ns",
                "start_ns",
                "end_ns",
                "time",
                "start",
                "end",
                "clock",
                "clock_id",
                "timestamp",
            ] {
                if let Some(value) = row.get(key) {
                    event[key] = value.clone();
                }
            }
            events.push((rank, event));
        }
        ensure!(
            events.len() <= 500_000,
            "change read too large, narrow the revision range or specify an id"
        );
    }
    // list, history, originals and rows all define a stable tie order.
    events.sort_by_key(|(rank, _)| *rank);
    Ok(events.into_iter().map(|(_, event)| event).collect())
}

pub fn read(v: &View, op: &str, args: &Value, scope: Option<&Scope>) -> Result<Value> {
    if op == "relevance" {
        return relevance(v, args, scope);
    }
    let limit = args["limit"].as_u64().unwrap_or(100);
    ensure!(
        (1..=1000).contains(&limit),
        "limit must be between 1 and 1000"
    );
    let token = args["cursor"]
        .as_str()
        .map(|s| -> Result<Value> { Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(s)?)?) })
        .transpose()?;
    let (pinned, offset) = if let Some(token) = &token {
        let revision = text(token, "revision")?;
        ensure!(
            args.get("revision").is_none_or(|r| r == revision),
            "cursor revision differs"
        );
        (
            v.at(revision)?,
            token["offset"].as_u64().context("invalid cursor")? as usize,
        )
    } else {
        (v.at(&v.revision)?, 0)
    };
    let mut items = match op {
        "changes" => changes(&pinned, scope, args)?,
        "related" => related(&pinned, scope, text(args, "id")?)?,
        _ => bail!("unknown operation"),
    };
    let total = items.len();
    ensure!(offset <= total, "invalid cursor");
    let end = total.min(offset + limit as usize);
    // Removal can make an earlier view incomplete. Refuse to apply an old
    // offset to a different visible list, including after a grant change.
    let fingerprint = digest(&serde_json::to_vec(&(
        v.project,
        op,
        &args["from"],
        &args["id"],
        &pinned.revision,
        scope.map(|p| &p.fingerprint),
        &items,
    ))?);
    if let Some(token) = token {
        ensure!(
            token["query"] == fingerprint,
            "cursor scope or evidence changed, reopen the view"
        );
    }
    let next = (end < total).then(|| {
        URL_SAFE_NO_PAD.encode(
            json!({"revision":pinned.revision,"offset":end,"query":fingerprint}).to_string(),
        )
    });
    Ok(
        json!({"revision":pinned.revision,"items":items.drain(offset..end).collect::<Vec<_>>(),"total":total,"cursor":next,"scope":if scope.is_none() {"project"} else {"visible evidence only"}}),
    )
}
