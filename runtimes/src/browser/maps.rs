use super::BrowserExtraction;
use crate::{Error, Extraction, Limits, Result, record, schema, source_maps::BoundMap};
use hunin_core::records::FieldType;
use serde_json::json;

/// binds debugger identities to the same profiler session; script ids alone are isolate-local.
pub fn project_chromium(
    map: &BoundMap,
    browser: &mut BrowserExtraction,
    stream_index: usize,
    script_url: &str,
    limits: Limits,
) -> Result<Extraction> {
    let stream = browser
        .streams
        .get_mut(stream_index)
        .ok_or_else(|| Error("invalid browser stream".into()))?;
    let session = stream.extraction.metadata["session_id"]
        .as_str()
        .ok_or_else(|| Error("chromium mapping needs a profiler session binding".into()))?
        .to_owned();
    let scripts: Vec<_> = browser
        .collection
        .records
        .iter()
        .filter(|r| {
            r.schema == "browser.script"
                && r.payload["metadata"]["sessionId"] == session
                && r.payload["metadata"]["url"] == script_url
        })
        .collect();
    if scripts.len() != 1 || scripts[0].payload["sha256"] != map.binding().generated_sha256 {
        return Err(Error(
            "chromium executed script does not match this session's source-map build".into(),
        ));
    }
    let id = scripts[0].payload["script_id"]
        .as_str()
        .ok_or_else(|| Error("chromium script id missing".into()))?;
    let mut result = map.frame_projection(limits);
    if let Some(area) = &stream.scratch {
        result.enable_spill(area)?;
    }
    super::visit(&mut stream.extraction, |node| {
        if let Some(mut row) = map.project_frame(id, node, None) {
            row.payload["generated_source"] = json!(stream.key);
            result.push(row)?;
        }
        Ok(())
    })?;
    result.metadata["generated_source"] = json!(stream.key);
    result.metadata["session_id"] = json!(session);
    result.metadata["subject_scope"] =
        json!("preserved from generated node; no page or operation ownership inferred");
    for definition in &mut result.schemas {
        definition.fields.insert(
            "generated_source".into(),
            hunin_core::records::FieldSchema {
                kind: FieldType::String,
                required: true,
                unit: None,
                meaning: "stream owning the source-local generated record".into(),
            },
        );
    }
    result.flush_spill()?;
    Ok(result)
}

pub fn project_safari(
    map: &BoundMap,
    stream: &mut super::BrowserStream,
    subject: &str,
    limits: Limits,
) -> Result<Extraction> {
    let mut scripts = Vec::new();
    let mut observed = std::collections::BTreeSet::new();
    super::visit(&mut stream.extraction, |r| {
        if r.schema == "safari.script"
            && r.payload["original_sha256"] == map.binding().generated_sha256
        {
            scripts.push(r.payload["id"].clone());
        }
        if r.schema == "safari.call"
            && let Some(id) = r.payload["function_id"].as_str()
        {
            observed.insert(id.to_owned());
        }
        Ok(())
    })?;
    let [script] = scripts.as_slice() else {
        return Err(Error(
            "Safari map requires one matching compiler-bound original script".into(),
        ));
    };
    let mut out = Extraction::new(
        limits,
        json!({"interpretation":"safari-instrumented-declaration-source-map-v1","generated_source":stream.key,"generated_sha256":map.binding().generated_sha256,"map_sha256":map.binding().map_sha256,"position_meaning":"compiler-observed original JS declaration; only functions with observed body events are projected"}),
    );
    if let Some(area) = &stream.scratch {
        out.enable_spill(area)?;
    }
    out.schemas = vec![schema(
        "browser.sourcemap-location",
        "original source location derived from the instrumented script's bound pre-transform source",
        &[
            (
                "generated_record",
                FieldType::String,
                None,
                "source-local safari.function record id",
            ),
            (
                "generated_source",
                FieldType::String,
                None,
                "stream owning the declaration and call events",
            ),
            (
                "source",
                FieldType::String,
                None,
                "original source map source",
            ),
            (
                "line",
                FieldType::Unsigned,
                None,
                "zero-based original line",
            ),
            (
                "column",
                FieldType::Unsigned,
                None,
                "zero-based utf-16 original column",
            ),
        ],
    )];
    super::visit(&mut stream.extraction, |row| {
        if row.schema != "safari.function"
            || row.payload["script"] != *script
            || !row.payload["id"]
                .as_str()
                .is_some_and(|id| observed.contains(id))
        {
            return Ok(());
        }
        let line = row.payload["line"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| Error("Safari generated line out of range".into()))?;
        let column = row.payload["column"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| Error("Safari generated column out of range".into()))?;
        let Some(original) = map.lookup(line, column) else {
            return Ok(());
        };
        let mut projected = record(
            format!("original:{}", row.id),
            "browser.sourcemap-location",
            subject,
            json!({"generated_record":row.id,"generated_source":stream.key,"generated_sha256":map.binding().generated_sha256,"map_sha256":map.binding().map_sha256,"source":original.source,"line":original.line,"column":original.column,"function_id":row.payload["id"]}),
        );
        projected.function = original.name.or_else(|| row.function.clone());
        projected.location = Some(format!(
            "{}:{}:{}",
            original.source,
            u64::from(original.line) + 1,
            u64::from(original.column) + 1
        ));
        out.push(projected)
    })?;
    out.flush_spill()?;
    Ok(out)
}

/// maps declaration coordinates only when debugger bytes and one profile window agree.
/// the returned records preserve references to the unchanged process-local frame rows.
pub fn project_gecko(
    map: &BoundMap,
    browser: &mut BrowserExtraction,
    script_url: &str,
    subject: &str,
    limits: Limits,
) -> Result<Extraction> {
    let descriptors: Vec<_> = browser
        .collection
        .records
        .iter()
        .filter(|r| r.schema == "browser.script" && r.payload["metadata"]["url"] == script_url)
        .collect();
    if descriptors.len() != 1 {
        return Err(Error(
            "gecko mapping needs one debugger script identity".into(),
        ));
    }
    let descriptor = descriptors[0];
    if descriptor.payload["sha256"].as_str() != Some(&map.binding().generated_sha256) {
        return Err(Error(
            "gecko executed script does not match map build".into(),
        ));
    }
    let page = descriptor.payload["metadata"]["page_url"]
        .as_str()
        .ok_or_else(|| Error("debugger page binding missing".into()))?;
    let mut matching_window = None;
    for (stream_i, stream) in browser.streams.iter_mut().enumerate() {
        if stream.extraction.metadata["format"] != "gecko-36" {
            return Err(Error(
                "gecko mapping requires gecko36 source streams".into(),
            ));
        }
        super::visit(&mut stream.extraction, |row| {
            if row.schema == "gecko.metadata"
                && row.payload["owner"] == "process"
                && row.payload["field"] == "pages"
            {
                let page_info = &row.payload["value"]["data"];
                if page_info["url"] == page {
                    let window = super::gecko::window_identity(&page_info["innerWindowID"])
                        .ok_or_else(|| {
                            Error("profile window identity is missing or nonexact".into())
                        })?;
                    if matching_window.replace((stream_i, window)).is_some() {
                        return Err(Error(
                            "debugger page URL identifies multiple windows".into(),
                        ));
                    }
                }
            }
            Ok(())
        })?;
    }
    let Some((stream_i, window)) = matching_window else {
        return Err(Error(
            "debugger page URL does not identify one profile window; mapping withheld".into(),
        ));
    };
    let stream = &mut browser.streams[stream_i];
    // firefox 160 registers GeckoMain as its native page main-thread name.
    // a worker's creator window does not bind that worker's executed script bytes.
    let mut main_threads = Vec::new();
    let mut window_columns = std::collections::BTreeMap::new();
    super::visit(&mut stream.extraction, |layout| {
        if layout.schema == "gecko.metadata"
            && layout.payload["field"] == "name"
            && layout.payload["value"]["data"] == "GeckoMain"
            && let Some(thread) = layout.payload["owner"].as_str()
        {
            main_threads.push(thread.to_owned());
        }
        if layout.schema != "gecko.table-schema" || layout.payload["table"] != "frameTable" {
            return Ok(());
        }
        let thread = layout.payload["thread"]
            .as_str()
            .ok_or_else(|| Error("gecko frame thread missing".into()))?;
        let column = layout.payload["schema"]["innerWindowID"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| Error("gecko frame window column missing".into()))?;
        if window_columns.insert(thread.to_owned(), column).is_some() {
            return Err(Error("duplicate gecko frame layout".into()));
        }
        Ok(())
    })?;
    let [main_thread] = main_threads.as_slice() else {
        return Err(Error(
            "gecko mapping requires one provider-defined page main thread".into(),
        ));
    };
    let mut result = Extraction::new(
        limits,
        json!({"interpretation":"gecko36-declaration-source-map-v2","generated_sha256":map.binding().generated_sha256,"map_sha256":map.binding().map_sha256,"process_stream":stream.key,"inner_window_id":window,"profile_thread":main_thread,"thread_binding":"provider-defined GeckoMain page thread; worker frames withheld even when creator window id matches","context":descriptor.payload["metadata"]["context"],"position_meaning":"function declaration in gecko36 location string, not sampled instruction"}),
    );
    if let Some(area) = &stream.scratch {
        result.enable_spill(area)?;
    }
    result.schemas = vec![schema(
        "browser.sourcemap-location",
        "original function declaration derived from debugger-bound script and process-local frame",
        &[
            (
                "generated_record",
                FieldType::String,
                None,
                "source-local gecko frame row id",
            ),
            (
                "generated_source",
                FieldType::String,
                None,
                "process stream owning generated record",
            ),
            (
                "source",
                FieldType::String,
                None,
                "original source map source",
            ),
            (
                "line",
                FieldType::Unsigned,
                None,
                "zero-based original line",
            ),
            (
                "column",
                FieldType::Unsigned,
                None,
                "zero-based utf-16 original column",
            ),
        ],
    )];
    super::visit(&mut stream.extraction, |row| {
        if row.schema != "gecko.table-row" || row.payload["table"] != "frameTable" {
            return Ok(());
        }
        let thread = row.payload["thread"]
            .as_str()
            .ok_or_else(|| Error("gecko frame thread missing".into()))?;
        if thread != main_thread {
            return Ok(());
        }
        let column = *window_columns
            .get(thread)
            .ok_or_else(|| Error("gecko frame layout missing".into()))?;
        if row.payload["values"][column].as_u64() != Some(window) {
            return Ok(());
        }
        let Some(coordinates) = row
            .location
            .as_deref()
            .and_then(|p| p.strip_prefix(script_url))
            .and_then(|p| p.strip_prefix(':'))
        else {
            return Ok(());
        };
        let Some((line, column)) = coordinates.split_once(':') else {
            return Ok(());
        };
        let Some(line) = line.parse::<u32>().ok().and_then(|v| v.checked_sub(1)) else {
            return Ok(());
        };
        let Some(column) = column.parse::<u32>().ok().and_then(|v| v.checked_sub(1)) else {
            return Ok(());
        };
        let Some(original) = map.lookup(line, column) else {
            return Ok(());
        };
        let mut projection = record(
            format!("original:{}", row.id),
            "browser.sourcemap-location",
            subject,
            json!({"generated_record":row.id,"generated_source":stream.key,"generated_sha256":map.binding().generated_sha256,"map_sha256":map.binding().map_sha256,"inner_window_id":window,"generated_line":line,"generated_column":column,"source":original.source,"line":original.line,"column":original.column}),
        );
        projection.function = original.name.or_else(|| row.function.clone());
        projection.location = Some(format!(
            "{}:{}:{}",
            original.source,
            u64::from(original.line) + 1,
            u64::from(original.column) + 1
        ));
        result.push(projection)
    })?;
    result.flush_spill()?;
    Ok(result)
}
