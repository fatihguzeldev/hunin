//! Reuse only directly declared files. Script URLs are presentation data and
//! never serve as file selectors. A missing match keeps generated locations.
use crate::stream::original;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

fn path(file: &Value) -> &Path {
    Path::new(file["path"].as_str().unwrap_or_default())
}
fn extension(file: &Value) -> Option<&str> {
    path(file).extension()?.to_str()
}
pub(super) fn inputs(files: &Value) -> Result<Vec<&Value>> {
    let selected = files
        .as_array()
        .context("expected browser inputs")?
        .iter()
        .filter(|file| matches!(extension(file), Some("js" | "mjs" | "cjs" | "map")))
        .collect::<Vec<_>>();
    ensure!(
        selected.len() <= 64,
        "at most 64 Chromium script and map inputs"
    );
    Ok(selected)
}
fn read(file: &Value, remaining: &mut u64) -> Result<String> {
    let len = file["bytes"].as_u64().context("missing file size")?;
    *remaining = remaining
        .checked_sub(len)
        .context("script binding byte limit")?;
    let (data, changed) = original(path(file), len)?;
    ensure!(
        !changed && file["sha256"] == format!("{:x}", Sha256::digest(&data)),
        "declared script or map changed"
    );
    Ok(String::from_utf8(data)?)
}
fn sibling(
    generated: &Path,
    name: &str,
    files: &[Value],
    remaining: &mut u64,
) -> Result<(String, Value)> {
    ensure!(
        name.ends_with(".map") && !name.contains(['/', '\\', ':']),
        "expected a declared sibling source map"
    );
    let path_to_map = generated.with_file_name(name);
    let map = files
        .iter()
        .find(|file| path(file) == path_to_map)
        .context("missing declared map")?;
    let text = read(map, remaining)?;
    let metadata: Value = serde_json::from_str(&text)?;
    ensure!(
        metadata["file"].as_str() == generated.file_name().and_then(|s| s.to_str()),
        "map names a different generated file"
    );
    Ok((text, map["sha256"].clone()))
}

fn reference(source: &str) -> Option<&str> {
    source
        .trim_end()
        .lines()
        .last()?
        .trim()
        .strip_prefix("//# sourceMappingURL=")
}

pub(super) fn prepared(script: &mut Value, files: &Value, remaining: &mut u64) {
    let Some(name) = script["source"]
        .as_str()
        .and_then(reference)
        .filter(|s| !s.starts_with("data:"))
    else {
        return;
    };
    let Some(file) = script["javascript_file"].as_str() else {
        return;
    };
    let inputs = files.as_array().map_or(&[][..], Vec::as_slice);
    match sibling(Path::new(file), name, inputs, remaining) {
        Ok((text, hash)) => {
            script["map"] = json!(text);
            script["map_sha256"] = hash;
        }
        Err(e) => script["mapping_reason"] = json!(e.to_string()),
    }
}

fn match_input(script: &mut Value, inputs: &Value, remaining: &mut u64) -> Result<()> {
    let files = inputs.as_array().context("missing declared inputs")?;
    let mut matches = files
        .iter()
        .filter(|file| extension(file) != Some("map") && file["sha256"] == script["sha256"]);
    let file = matches
        .next()
        .context("no declared script matches the engine hash")?;
    ensure!(matches.next().is_none(), "ambiguous script bindings");
    let source = read(file, remaining)?;
    script["input_sha256"] = file["sha256"].clone();
    let generated = path(file);
    if !source.contains("sourceMappingURL=") && script["sourceMapURL"].is_null() {
        script["javascript_file"] = file["path"].clone();
    } else if let Some(name) = script["sourceMapURL"]
        .as_str()
        .filter(|s| !s.starts_with("data:"))
    {
        ensure!(
            reference(&source) == Some(name),
            "source map does not match script reference"
        );
        let (text, hash) = sibling(generated, name, files, remaining)?;
        script["map"] = json!(text);
        script["map_sha256"] = hash;
    }
    script["source"] = json!(source);
    Ok(())
}
pub(super) fn bind(engine: &Value, inputs: &Value, remaining: &mut u64) -> Value {
    let mut script = engine.clone();
    if let Err(error) = match_input(&mut script, inputs, remaining) {
        script["reason"] = json!(error.to_string());
    }
    script.as_object_mut().unwrap().remove("sourceMapURL");
    script
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::file_binding;

    #[test]
    fn prepared_map_requires_unchanged_named_sibling_in_declared_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let generated = dir.path().canonicalize().unwrap().join("probe.js");
        let path = generated.with_extension("js.map");
        let map = json!({"version":3,"file":"probe.js","sources":["probe.ts"],
            "names":[],"mappings":"AAAA"})
        .to_string();
        std::fs::write(&path, &map).unwrap();
        let files = json!([file_binding(&path).unwrap()]);
        let bind = |reference: &str, declared: &Value, mut budget: u64| {
            let mut script = json!({"javascript_file":generated,
                "source":format!("run()\n//# sourceMappingURL={reference}\n")});
            prepared(&mut script, declared, &mut budget);
            script
        };
        let script = bind("probe.js.map", &files, 4 << 20);
        assert_eq!(script["map"], map);
        assert_eq!(script["map_sha256"], files[0]["sha256"]);
        for missing in [
            bind("probe.js.map", &json!([]), 4 << 20),
            bind("../probe.js.map", &files, 4 << 20),
            bind("https://example.invalid/probe.js.map", &files, 4 << 20),
            bind("probe.js.map", &files, 1),
        ] {
            assert!(missing.get("map").is_none());
            assert!(missing["mapping_reason"].is_string());
        }
        std::fs::write(&path, map.replace("probe.js", "other.js")).unwrap();
        assert_eq!(
            bind("probe.js.map", &files, 4 << 20)["mapping_reason"],
            "declared script or map changed"
        );
        let files = json!([file_binding(&path).unwrap()]);
        assert_eq!(
            bind("probe.js.map", &files, 4 << 20)["mapping_reason"],
            "map names a different generated file"
        );
    }
}
