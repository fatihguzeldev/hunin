use super::BrowserStream;
use crate::profile::{Document, Index};
use crate::{Error, Extraction, Limits, Result, v8};
use hunin_core::records::{FieldSchema, FieldType};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
enum Scope {
    #[default]
    Unbound,
    Context(String),
    Mixed,
}

// a cdp profiler session observes an isolate, which can include several page contexts.
fn project_contexts(
    extraction: &mut Extraction,
    body: &Value,
    profile: &Value,
    area: Option<&Path>,
) -> Result<()> {
    let isolate = profile["isolateId"].as_str();
    let mut contexts: BTreeMap<(&str, u64), Vec<&Value>> = BTreeMap::new();
    for context in body["executionContexts"].as_array().into_iter().flatten() {
        if let (Some(session), Some(id)) = (context["sessionId"].as_str(), context["id"].as_u64()) {
            contexts.entry((session, id)).or_default().push(context);
        }
    }
    let mut scripts: BTreeMap<(&str, &str), BTreeMap<String, Value>> = BTreeMap::new();
    if let Some(isolate) = isolate.filter(|id| !id.is_empty() && id.len() <= 128) {
        for script in body["scripts"].as_array().into_iter().flatten() {
            if script["isolateId"] != isolate {
                continue;
            }
            let (Some(script_id), Some(url), Some(session), Some(id)) = (
                script["scriptId"].as_str(),
                script["url"].as_str(),
                script["sessionId"].as_str(),
                script["executionContextId"].as_u64(),
            ) else {
                continue;
            };
            if let Some(contexts) = contexts.get(&(session, id))
                && contexts.len() == 1
            {
                let context = contexts[0];
                scripts.entry((script_id, url)).or_default().insert(
                    format!("isolate-{isolate}:context-{id}"),
                    json!({
                        "isolate_id": isolate,
                        "execution_context_id": id,
                        "unique_id": context["uniqueId"],
                        "frame_id": context["auxData"]["frameId"],
                        "target_id": script["targetId"],
                        "origin": "captured isolate + script id/url + execution context; not page CPU ownership"
                    }),
                );
            }
        }
    }
    let bindings = Index::<String>::new(area)?;
    let parents = Index::<u64>::new(area)?;
    super::visit(extraction, |node| {
        if node.schema == "v8.edge" {
            parents.insert(
                node.payload["child"].as_u64().unwrap(),
                node.payload["parent"].as_u64().unwrap(),
            )?;
        }
        if node.schema == "v8.node" {
            let id = node.payload["id"].as_u64().unwrap();
            let frame = &node.payload["callFrame"];
            if let Some(candidates) = scripts.get(&(
                frame["scriptId"].as_str().unwrap(),
                frame["url"].as_str().unwrap(),
            )) && candidates.len() == 1
            {
                let (subject, _) = candidates.iter().next().unwrap();
                bindings.insert(id, subject.clone())?;
            }
        }
        Ok(())
    })?;
    let context_bindings: BTreeMap<_, _> = scripts
        .values()
        .flat_map(|values| values.iter())
        .map(|(subject, binding)| (subject.clone(), binding.clone()))
        .collect();
    // v8 extraction already checked that the graph is acyclic. avoid
    // an unbounded in-memory path when a sample has deep ancestry.
    let stack_scopes = Index::<Scope>::new(area)?;
    let resolve = |node| -> Result<Scope> {
        if let Some(scope) = stack_scopes.get(node)? {
            return Ok(scope);
        }
        let mut scope = Scope::Unbound;
        let mut at = Some(node);
        while let Some(id) = at {
            if let Some(subject) = bindings.get(id)? {
                scope = match scope {
                    Scope::Unbound => Scope::Context(subject),
                    Scope::Context(ref previous) if previous == &subject => scope,
                    _ => Scope::Mixed,
                };
                if matches!(scope, Scope::Mixed) {
                    break;
                }
            }
            at = parents.get(id)?;
        }
        stack_scopes.insert(node, scope.clone())?;
        Ok(scope)
    };
    for schema in &mut extraction.schemas {
        schema.fields.insert(
            "browser_scope".into(),
            FieldSchema {
                kind: FieldType::Object,
                required: false,
                unit: None,
                meaning: "source-matched execution context, or explicitly unresolved/mixed profile scope; no page CPU ownership".into(),
            },
        );
    }
    let records = std::mem::take(&mut extraction.records);
    extraction.output_bytes = 0;
    let mut spool = extraction.spill.take();
    extraction.tail_bytes = 0;
    if let Some(area) = area {
        extraction.enable_spill(area)?;
    }
    let mut project = |mut record: hunin_core::records::Record| -> Result<()> {
        let node = match record.schema.as_str() {
            "v8.node" => record.payload["id"].as_u64(),
            "v8.sample" | "v8.position-tick" => record.payload["node"].as_u64(),
            _ => None,
        };
        if let Some(node) = node {
            let scope = if record.schema == "v8.sample" {
                resolve(node)?
            } else {
                bindings.get(node)?.map(Scope::Context).unwrap_or_default()
            };
            let scope = match scope {
                Scope::Context(subject) => {
                    record.subject = subject.clone();
                    context_bindings[&subject].clone()
                }
                Scope::Unbound => {
                    json!({
                        "status": "unbound",
                        "origin": "broad exported profiler scope; no selected-page inference"
                    })
                }
                Scope::Mixed => {
                    json!({
                        "status": "mixed stack contexts",
                        "origin": "broad exported profiler scope; individual node records retain captured context bindings"
                    })
                }
            };
            record
                .payload
                .as_object_mut()
                .unwrap()
                .insert("browser_scope".into(), scope);
        }
        extraction.push(record)
    };
    if let Some(ref mut store) = spool {
        store
            .visit(|row| project(row).map_err(std::io::Error::other))
            .map_err(|e| Error(e.to_string()))?;
    }
    for row in records {
        project(row)?;
    }
    extraction.flush_spill()?;

    extraction.metadata["subject_projection"] = json!(
        "profile headers/edges have broad profiler scope; function nodes use captured isolate/script/context identity; samples project only a single unambiguous stack context"
    );
    Ok(())
}

pub(super) fn extract(
    body: &Value,
    mut remaining_limits: Limits,
    area: Option<&Path>,
) -> Result<Vec<BrowserStream>> {
    let profiles = body["profiles"]
        .as_array()
        .ok_or_else(|| Error("chromium profiles missing".into()))?;
    if profiles.is_empty() || profiles.len() > 128 {
        return Err(Error("chromium needs 1..=128 target profiles".into()));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut streams = Vec::new();
    for (index, profile) in profiles.iter().enumerate() {
        let target = profile["targetId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .ok_or_else(|| Error("invalid profiler target id".into()))?;
        if !seen.insert(target) {
            return Err(Error("duplicate browser target profile".into()));
        }
        let subject = format!("profile-{target}");
        let mut extracted = if let Some(name) = profile.get("profileFile") {
            let expected = format!("chromium-{index}.json");
            let area = area.ok_or_else(|| Error("missing chromium scratch".into()))?;
            if name != &expected || profile.get("profile").is_some() {
                return Err(Error("invalid chromium profile binding".into()));
            }
            let file = crate::artifact::open_regular(&area.join(expected))?;
            if file.metadata().map_err(|e| Error(e.to_string()))?.len()
                > remaining_limits.max_input_bytes as u64
            {
                return Err(Error("chromium input byte budget exceeded".into()));
            }
            let document = Document::file(file, area, &["nodes", "samples", "timeDeltas"])?;
            v8::extract_doc(document, &subject, remaining_limits)?
        } else {
            v8::extract(
                &serde_json::to_vec(&profile["profile"]).map_err(|e| Error(e.to_string()))?,
                &subject,
                remaining_limits,
            )?
        };
        project_contexts(&mut extracted, body, profile, area)?;
        let binding = profile
            .as_object()
            .ok_or_else(|| Error("invalid target profile binding".into()))?
            .iter()
            .filter(|(key, _)| *key != "profile")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let metadata = extracted
            .metadata
            .as_object_mut()
            .ok_or_else(|| Error("invalid v8 source metadata".into()))?;
        metadata.insert("browser".into(), json!("chromium"));
        metadata.insert("target_id".into(), json!(target));
        metadata.insert("session_id".into(), profile["sessionId"].clone());
        metadata.insert("target_binding".into(), Value::Object(binding));
        metadata.insert(
            "clock_scope".into(),
            json!("this exported target profile; no implicit cross-target alignment"),
        );
        metadata.insert("version".into(), body["version"].clone());
        remaining_limits = super::remaining_after(&extracted)?;
        streams.push(BrowserStream {
            key: format!("target-{target}"),
            process_id: None,
            extraction: extracted,
            interpretation: "browser-v8-v2",
        });
    }
    Ok(streams)
}

pub(super) fn coverage_warnings(body: &Value) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    let Some(targets) = body["targets"].as_array() else {
        return Ok(vec![
            "target readiness roster unavailable; worker coverage is unverified".into(),
        ]);
    };
    if targets.len() > 128 {
        return Err(Error("browser target roster exceeds budget".into()));
    }
    let mut seen = std::collections::BTreeSet::new();
    for target in targets {
        let id = target["targetId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 128)
            .ok_or_else(|| Error("invalid declared target id".into()))?;
        if !seen.insert(id) {
            return Err(Error("duplicate declared target identity".into()));
        }
        let matching = body["profiles"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|profile| {
                profile["targetId"] == id && profile["sessionId"] == target["sessionId"]
            });
        if target["ready"] != true || matching.is_none() {
            warnings.push(format!(
                "declared {} target {id} did not provide an acknowledged matching profile",
                target["type"].as_str().unwrap_or("unknown")
            ));
        }
    }
    for profile in body["profiles"].as_array().into_iter().flatten() {
        if !profile["targetId"]
            .as_str()
            .is_some_and(|id| seen.contains(id))
        {
            warnings.push("exported profile has no declared target binding".into());
        }
    }
    Ok(warnings)
}
