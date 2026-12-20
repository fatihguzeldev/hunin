//! consume only an existing file-api reply. creating a query or running cmake
//! would modify the checkout during discovery.
use super::{Context, Error, Result, io};
use crate::artifact::bounded_file;
use serde_json::Value;
use std::path::{Component, Path};

fn choose() -> Error {
    Error("select the CMake artifact explicitly in libraries".into())
}

fn read(path: &Path) -> Result<Value> {
    serde_json::from_slice(&bounded_file(path, 1024 * 1024)?).map_err(|_| choose())
}

fn object(reply: &Path, reference: &Value) -> Result<Value> {
    let path = Path::new(reference["jsonFile"].as_str().ok_or_else(choose)?);
    if !matches!(
        path.components().collect::<Vec<_>>().as_slice(),
        [Component::Normal(_)]
    ) {
        return Err(choose());
    }
    read(&reply.join(path))
}

pub(super) fn discover(cx: &mut Context) -> Result<()> {
    let build = cx.root.join("build");
    let reply = build.join(".cmake/api/v1/reply");
    if !reply.is_dir() {
        return Ok(());
    }
    let base = build.canonicalize().map_err(io)?;
    let root = cx.root.canonicalize().map_err(io)?;
    if !base.starts_with(&root) || !reply.canonicalize().map_err(io)?.starts_with(&base) {
        return Err(choose());
    }
    let mut index = None;
    for (n, file) in reply.read_dir().map_err(io)?.enumerate() {
        if n >= 4096 {
            return Err(choose());
        }
        let file = file.map_err(io)?;
        let name = file.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("index-")
            && name.ends_with(".json")
            && index.replace(file.path()).is_some()
        {
            return Err(choose());
        }
    }
    let Some(index) = index else { return Ok(()) };
    let info = read(&index)?;
    let mut models = info["objects"]
        .as_array()
        .ok_or_else(choose)?
        .iter()
        .filter(|v| v["kind"] == "codemodel" && v["version"]["major"] == 2);
    let Some(model) = models.next() else {
        return Ok(());
    };
    let model = object(&reply, model)?;
    let matches = |key: &str, expected: &Path| {
        model["paths"][key]
            .as_str()
            .map(Path::new)
            .filter(|p| p.is_absolute())
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|p| p == expected)
    };
    if models.next().is_some() || !matches("source", &root) || !matches("build", &base) {
        return Err(choose());
    }
    let [configuration] = model["configurations"]
        .as_array()
        .ok_or_else(choose)?
        .as_slice()
    else {
        return Err(choose());
    };
    let [target] = configuration["targets"]
        .as_array()
        .ok_or_else(choose)?
        .as_slice()
    else {
        return Err(choose());
    };
    let target = object(&reply, target)?;
    if target["type"] != "STATIC_LIBRARY" {
        return Ok(());
    }
    let [artifact] = target["artifacts"]
        .as_array()
        .ok_or_else(choose)?
        .as_slice()
    else {
        return Err(choose());
    };
    let rel = Path::new(artifact["path"].as_str().ok_or_else(choose)?);
    if !rel.components().all(|c| matches!(c, Component::Normal(_)))
        || !matches!(rel.extension().and_then(|s| s.to_str()), Some("a" | "lib"))
    {
        return Err(choose());
    }
    let path = build.join(rel);
    if !path.is_file() || !path.canonicalize().map_err(io)?.starts_with(base) {
        return Err(choose());
    }
    cx.libraries.push(path);
    Ok(())
}
