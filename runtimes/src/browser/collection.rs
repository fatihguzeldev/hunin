use hunin_core::records::FieldType;
use serde_json::{Value, json};

use super::{cdp, gecko};
use crate::{Error, Extraction, Limits, Result, record, schema};

pub fn collection_schemas() -> Vec<hunin_core::records::RecordSchema> {
    let mut schemas = vec![
        schema(
            "browser.collection",
            "browser collection identity, scope and exported stream bindings",
            &[
                (
                    "kind",
                    FieldType::String,
                    None,
                    "actual browser source kind",
                ),
                (
                    "metadata",
                    FieldType::Object,
                    None,
                    "source configuration, browser identity and scope",
                ),
                (
                    "coverage",
                    FieldType::Object,
                    None,
                    "source roster/export gaps and interpretation; not page ownership",
                ),
            ],
        ),
        schema(
            "prepared.report",
            "prepared browser application outcome, separate from collection success",
            &[(
                "outcome",
                FieldType::String,
                None,
                "application completion status",
            )],
        ),
        schema(
            "browser.script",
            "executed script identity from the browser debugger",
            &[
                (
                    "script_id",
                    FieldType::String,
                    None,
                    "browser source-local script id",
                ),
                (
                    "sha256",
                    FieldType::String,
                    None,
                    "sha256 of exact debugger-returned script bytes",
                ),
                (
                    "metadata",
                    FieldType::Object,
                    None,
                    "script url, session, range and optional producer fields",
                ),
            ],
        ),
        schema(
            "browser.script-chunk",
            "bounded exact UTF-8 executed script content",
            &[
                (
                    "script_id",
                    FieldType::String,
                    None,
                    "script descriptor identity",
                ),
                ("index", FieldType::Unsigned, None, "ordered content chunk"),
                (
                    "text",
                    FieldType::String,
                    None,
                    "actual debugger-returned source text",
                ),
            ],
        ),
    ];
    for (name, meaning) in [
        (
            "browser.target",
            "declared profiler roster, reported targets and identity-only observers; role is explicit",
        ),
        (
            "browser.execution-context",
            "Runtime.executionContextCreated identity including source session and raw frame binding",
        ),
        (
            "browser.frame",
            "raw Page.getFrameTree frame and its source target/session",
        ),
        (
            "browser.browsing-context",
            "raw BiDi browsing context and selection metadata",
        ),
        (
            "browser.realm",
            "raw BiDi realm identity, worker ownership and context bindings",
        ),
    ] {
        schemas.push(schema(name, meaning, &[
            ("role", FieldType::String, None, "source identity collection role"),
            ("binding", FieldType::Object, None, "source-specific identity fields preserved without inferred operation ownership"),
        ]));
    }
    schemas
}

fn identity_records(out: &mut Extraction, body: &Value, subject: &str) -> Result<()> {
    for (field, role) in [
        ("targets", "profiler-roster"),
        ("reportedTargets", "reported-target"),
        ("contextObservers", "context-observer"),
    ] {
        for (index, binding) in body[field].as_array().into_iter().flatten().enumerate() {
            out.push(record(
                format!("identity:{field}:{index}"),
                "browser.target",
                subject,
                json!({"role":role,"binding":binding}),
            ))?;
        }
    }
    for (index, binding) in body["executionContexts"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        out.push(record(
            format!("identity:context:{index}"),
            "browser.execution-context",
            subject,
            json!({"role":"execution-context-created","binding":binding}),
        ))?;
    }
    for (tree_index, tree) in body["frameTrees"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let mut pending = vec![(&tree["frameTree"], 0usize)];
        let mut index = 0;
        while let Some((node, depth)) = pending.pop() {
            if depth > 32 {
                return Err(Error("browser frame tree exceeds depth budget".into()));
            }
            out.push(record(format!("identity:frame:{tree_index}:{index}"),"browser.frame",subject,json!({
                "role": "page-frame-tree",
                "binding": {"frame":node["frame"],"targetId":tree["targetId"],"sessionId":tree["sessionId"]}
            })))?;
            index += 1;
            pending.extend(
                node["childFrames"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|child| (child, depth + 1)),
            );
        }
    }
    for (index, binding) in body["scopeBindings"]["contexts"]["contexts"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        out.push(record(
            format!("identity:browsing-context:{index}"),
            "browser.browsing-context",
            subject,
            json!({
                "role": "bidi-context-tree",
                "binding": binding,
                "selected": binding["context"]==body["scopeBindings"]["selectedContext"]
            }),
        ))?;
    }
    for (index, binding) in body["scopeBindings"]["realms"]["realms"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        out.push(record(
            format!("identity:realm:{index}"),
            "browser.realm",
            subject,
            json!({"role":"bidi-realm","binding":binding}),
        ))?;
    }
    Ok(())
}

pub(super) fn collect<'a>(
    body: &'a Value,
    subject: &str,
    limits: Limits,
    report: Option<Value>,
    tables: Option<&gecko::Tables<'_>>,
) -> Result<(&'a str, Extraction)> {
    let kind = body["kind"]
        .as_str()
        .ok_or_else(|| Error("missing browser source kind".into()))?;
    let mut collection = Extraction::new(limits, json!({"interpretation":"browser-collection-v2"}));
    collection.schemas = collection_schemas();
    collection.warnings = match kind {
        "chromium" => cdp::coverage_warnings(body)?,
        "firefox" => gecko::coverage_warnings(body, tables)?,
        _ => Vec::new(),
    };
    collection.capture_complete = collection.warnings.is_empty();
    if body["sourceFailures"]
        .as_array()
        .is_some_and(|v| !v.is_empty())
    {
        collection.capture_complete = false;
        collection.warnings.push(
            "one or more declared browser sources failed to arm or export; see collection metadata"
                .into(),
        );
    }
    let metadata: serde_json::Map<String, Value> = body
        .as_object()
        .ok_or_else(|| Error("browser source must be an object".into()))?
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "profiles" | "profile" | "scripts"))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    collection.push(record(
        "collection".into(),
        "browser.collection",
        subject,
        json!({
            "kind": kind,
            "metadata": metadata,
            "coverage": {"complete":collection.capture_complete,"warnings":collection.warnings,"meaning":"declared source export coverage, not exclusive selected-page execution"}
        }),
    ))?;
    identity_records(&mut collection, body, subject)?;
    if let Some(report) = report {
        if !report["outcome"].is_string() {
            return Err(Error("browser report needs an application outcome".into()));
        }
        collection.push(record(
            "prepared-report".into(),
            "prepared.report",
            subject,
            report,
        ))?;
    }
    for (index, script) in body["scripts"].as_array().into_iter().flatten().enumerate() {
        let descriptor = script
            .as_object()
            .ok_or_else(|| Error("invalid executed script descriptor".into()))?;
        let source = script["source"]
            .as_str()
            .ok_or_else(|| Error("executed script bytes missing".into()))?;
        let metadata: serde_json::Map<String, Value> = descriptor
            .iter()
            .filter(|(key, _)| *key != "source")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if source.len() > 512 * 1024 {
            return Err(Error("script content exceeds identity budget".into()));
        }
        let id = script["scriptId"]
            .as_str()
            .ok_or_else(|| Error("script id missing".into()))?;
        let hash = script["sha256"]
            .as_str()
            .ok_or_else(|| Error("script hash missing".into()))?;
        if crate::source_maps::digest(source.as_bytes()) != hash {
            return Err(Error("executed script content/hash conflict".into()));
        }
        collection.push(record(
            format!("script:{index}"),
            "browser.script",
            subject,
            json!({"script_id":id,"sha256":hash,"metadata":metadata}),
        ))?;
        let mut start = 0;
        let mut chunk = 0;
        while start < source.len() {
            let mut end = (start + 32 * 1024).min(source.len());
            while !source.is_char_boundary(end) {
                end -= 1;
            }
            collection.push(record(
                format!("script:{index}:chunk:{chunk}"),
                "browser.script-chunk",
                subject,
                json!({"script_id":id,"index":chunk,"text":&source[start..end]}),
            ))?;
            start = end;
            chunk += 1;
        }
    }
    Ok((kind, collection))
}
