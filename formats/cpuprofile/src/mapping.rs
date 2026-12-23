//! Optional, producer-supplied bindings. Never fetch URLs or read script paths.
//! Keep V8's generated coordinates and name intact even for a matched token.
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use oxc_sourcemap::SourceMap;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn map(script: &Value, source: &str) -> Result<(String, SourceMap<'static>)> {
    let bytes = if let Some(external) = script.get("map") {
        let bytes = external
            .as_str()
            .context("expected map JSON string")?
            .as_bytes();
        ensure!(script["map_sha256"] == digest(bytes), "map digest mismatch");
        bytes.to_vec()
    } else {
        let data = source
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .and_then(|line| {
                line.trim()
                    .strip_prefix("//# sourceMappingURL=data:application/json;")
            })
            .context("no embedded map")?;
        let body = data.strip_prefix("charset=utf-8;").unwrap_or(data);
        STANDARD.decode(
            body.strip_prefix("base64,")
                .context("unsupported embedded encoding")?,
        )?
    };
    ensure!(bytes.len() <= 4 * 1024 * 1024, "map exceeds 4 MiB");
    let raw: oxc_sourcemap::JSONSourceMap = serde_json::from_slice(&bytes)?;
    // A separately supplied map can be current and correctly hashed yet
    // generated for a different module. Compare against the bound file,
    // never a filename inferred from the (possibly user-supplied) URL.
    if script.get("map").is_some()
        && let Some(name) = raw.file.as_deref()
        && let Some(file) = script["javascript_file"]
            .as_str()
            .or_else(|| script["loader_file"].as_str())
    {
        ensure!(
            name == file || file.rsplit(['/', '\\']).next() == Some(name),
            "map names a different generated file"
        );
    }
    ensure!(
        raw.sources.len() + raw.names.len() + raw.mappings.split([',', ';']).count() <= 250_000,
        "map exceeds record budget"
    );
    ensure!(
        raw.source_root.as_ref().is_none_or(|r| r.len() <= 4096)
            && raw
                .sources
                .iter()
                .chain(&raw.names)
                .all(|s| s.len() <= 4096),
        "map path or name exceeds limit"
    );
    let map = SourceMap::from_json(raw)?;
    let mut previous = None;
    for token in map.get_tokens() {
        let key = (token.get_dst_line(), token.get_dst_col());
        ensure!(
            previous.is_none_or(|pos| pos < key),
            "ambiguous or unordered map"
        );
        previous = Some(key);
    }
    Ok((digest(&bytes), map))
}

pub fn bind_script(
    script: &Value,
    frames: &mut [&mut Value],
    status: &mut Value,
    remaining: usize,
) -> Result<()> {
    let code = script["source"]
        .as_str()
        .context("missing generated source")?;
    let build = digest(code.as_bytes());
    ensure!(script["sha256"] == build, "script digest mismatch");
    ensure!(
        script["url"].is_string() && frames.iter().all(|f| f["url"] == script["url"]),
        "script URL mismatch"
    );
    ensure!(
        ["startLine", "startColumn"]
            .iter()
            .all(|k| script.get(*k).is_none_or(|v| v == 0)),
        "nonzero script offset"
    );
    status["build"] = json!(build);
    for frame in frames.iter_mut() {
        frame["build"] = json!(build);
    }
    let typescript = script["typescript_file"].as_str();
    if script.get("map").is_none()
        && !code.contains("sourceMappingURL=")
        && let Some(file) = typescript
            .or_else(|| script["loader_file"].as_str())
            .or_else(|| script["javascript_file"].as_str())
    {
        ensure!(
            file.len() <= 4096 && frames.len().saturating_mul(file.len() + 300) <= remaining,
            "script location expansion exceeds limit"
        );
        let mut matched = 0;
        for frame in frames.iter_mut() {
            if frame["lineNumber"].is_u64() && frame["columnNumber"].is_u64() {
                frame["original"] = json!({"file": file, "lineNumber": frame["lineNumber"],
                    "columnNumber": frame["columnNumber"]});
                if typescript.is_some() {
                    frame["original"]["sha256"] = script["input_sha256"].clone();
                    frame["original"]["method"] = json!("node strip types");
                }
                matched += 1;
            }
        }
        status["method"] = json!(if typescript.is_some() {
            "node strip types"
        } else if script["loader_file"].is_string() {
            "bound Bun module"
        } else {
            "matched JavaScript"
        });
        status["matched"] = json!(matched);
        return Ok(());
    }
    let (hash, map) = map(script, code)?;
    let max_token = 400
        + map.get_source_root().map_or(0, str::len)
        + map.get_sources().map(str::len).max().unwrap_or(0)
        + map.get_names().map(str::len).max().unwrap_or(0);
    ensure!(
        frames.len().saturating_mul(max_token) <= remaining,
        "source map expansion exceeds limit"
    );
    let table = map.generate_lookup_table();
    let mut matched = 0;
    for frame in frames.iter_mut() {
        frame["mapping"] = json!(hash);
        let coordinate = |k: &str| u32::try_from(frame[k].as_u64()?).ok();
        let (Some(line), Some(column)) = (coordinate("lineNumber"), coordinate("columnNumber"))
        else {
            continue;
        };
        if let Some(token) = map.lookup_source_view_token(&table, line, column)
            && let Some(path) = token.get_source()
        {
            frame["original"] = json!({"file":path,"sourceRoot":map.get_source_root(),"name":token.get_name(),
                "lineNumber":token.get_src_line(),"columnNumber":token.get_src_col(),
                "segment_column":token.get_dst_col()});
            matched += 1;
        }
    }
    status["matched"] = json!(matched);
    status["mapping"] = json!(hash);
    Ok(())
}

pub(crate) fn apply(
    profile: &Value,
    frames: &mut HashMap<u64, Value>,
    rows: &mut Vec<Value>,
    remaining: &mut usize,
) -> Result<()> {
    let Some(scripts) = profile.get("scripts") else {
        return Ok(());
    };
    let scripts = scripts.as_array().context("expected scripts array")?;
    ensure!(scripts.len() <= 4096, "too many scripts");
    let mut grouped = HashMap::<String, Vec<&mut Value>>::new();
    for frame in frames.values_mut() {
        if let Some(id) = frame["scriptId"].as_str() {
            grouped.entry(id.to_owned()).or_default().push(frame);
        }
    }
    let mut bindings = HashMap::new();
    for script in scripts {
        let id = script["scriptId"]
            .as_str()
            .context("missing script identity")?;
        bindings
            .entry(id)
            .and_modify(|entry| *entry = None)
            .or_insert(Some(script));
    }
    for script in scripts {
        let id = script["scriptId"].as_str().unwrap();
        let group = grouped.entry(id.to_owned()).or_default();
        let mut status = json!({"kind":"cpuprofile.script","scriptId":id,"url":script["url"],
             "method":"source-map-v3","authority":"producer-supplied binding","frames":group.len()});
        status["execution_context"] = script["executionContextId"].clone();
        if let Some(hash) = script.get("transpiled_sha256") {
            status["transpiled_sha256"] = hash.clone();
        }
        if let Some(hash) = script.get("instrumented_sha256") {
            status["instrumented_sha256"] = hash.clone();
        } else if let Some(hash) = script.get("sha256") {
            status["engine_sha256"] = hash.clone();
        }
        if let Some(input) = script.get("input_sha256") {
            status["input_sha256"] = input.clone();
        }
        if bindings[id].is_some()
            && script["executionContextId"].is_u64()
            && group.iter().all(|frame| frame["url"] == script["url"])
        {
            for frame in group.iter_mut() {
                frame["execution_context"] = script["executionContextId"].clone();
                if script["sha256"].as_str().is_some_and(|h| h.len() == 64) {
                    frame["engine_sha256"] = script["sha256"].clone();
                }
            }
        }
        if bindings[id].is_none() {
            status["reason"] = json!("ambiguous script identity");
        } else if let Some(reason) = script.get("reason") {
            status["reason"] = reason.clone();
        } else if let Err(error) = bind_script(script, group, &mut status, *remaining) {
            status["reason"] = json!(error.to_string());
        } else {
            for frame in group.iter() {
                *remaining = remaining
                    .checked_sub(serde_json::to_vec(&frame["original"])?.len() + 160)
                    .context("source map expansion exceeds limit")?;
            }
        }
        rows.push(status);
    }
    Ok(())
}
