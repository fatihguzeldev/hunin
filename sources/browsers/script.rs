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
            name.ends_with(".map")
                && !name.contains(['/', '\\', ':'])
                && source
                    .trim_end()
                    .lines()
                    .last()
                    .is_some_and(
                        |line| line.trim().strip_prefix("//# sourceMappingURL=") == Some(name)
                    ),
            "expected an explicit sibling map matching the script reference"
        );
        let map = files
            .iter()
            .find(|file| path(file) == generated.with_file_name(name))
            .context("missing declared map")?;
        let text = read(map, remaining)?;
        let metadata: Value = serde_json::from_str(&text)?;
        ensure!(
            metadata["file"].as_str() == generated.file_name().and_then(|s| s.to_str()),
            "map names a different generated file"
        );
        script["map"] = json!(text);
        script["map_sha256"] = map["sha256"].clone();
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
