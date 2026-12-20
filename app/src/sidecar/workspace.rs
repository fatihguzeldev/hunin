//! editable workspaces and host execution snapshots have independent lifetimes.
use super::{Result, complete, only, state::State, text};
use crate::inputs::tree;
use hunin_core::project::Project;
use hunin_runtimes::sdk;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

pub(super) const LIFETIME: &str = "private host scratch until explicit release_sdk. review the digest again after edits. approved snapshots live separately until unbind.";

fn area(project: &Project, prefix: &str) -> Result<tempfile::TempDir> {
    let root = project.directory().join("tmp");
    if !fs::symlink_metadata(&root)?.is_dir() {
        return Err("invalid scratch root".into());
    }
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    Ok(builder.prefix(prefix).tempdir_in(root.canonicalize()?)?)
}

fn location(item: &Value) -> Result<PathBuf> {
    let root = PathBuf::from(text(item, "path")?);
    if !root.is_dir() || root.canonicalize()? != root {
        return Err("workspace unavailable, stage a new workspace with a fresh key".into());
    }
    Ok(root)
}

pub(super) fn stage(project: &Project, a: &Value, state: &State) -> Result<Value> {
    let d = &a["details"];
    if a["action"] == "release_sdk" {
        only(d, "workspace digest")?;
        let id = text(d, "workspace")?;
        let item = state.get("workspace", id)?.ok_or("workspace not found")?;
        let path = location(&item)?;
        let digest = tree(&path, None)?;
        if d.get("digest").unwrap_or(&item["digest"]) != &digest {
            return Ok(
                json!({"status":"incomplete","reason":"review changed workspace before release","next":{"name":"hunin_configure","arguments":{"project":project.binding(),"action":"release_sdk","request_id":Project::new_id()?,"details":{"workspace":id,"digest":digest}}}}),
            );
        }
        fs::remove_dir_all(path)?;
        state.remove("workspace", id)?;
        return Ok(complete(json!({"released":id})));
    }
    only(d, "language runtime browser bundle name context")?;
    if let Some(name) = d.get("name") {
        let name = name.as_str().ok_or("invalid probe name")?;
        if name.is_empty()
            || name.len() > 128
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || d.get("context").is_none()
        {
            return Err("expected a short probe name and context".into());
        }
        if state.named(name)?.is_some() {
            return Err("a workspace with this name already exists".into());
        }
    }
    let optional = |key| d.get(key).map(|_| text(d, key)).transpose();
    let browser = optional("browser")?;
    let target = sdk::describe(text(d, "language")?, optional("runtime")?, browser)?;
    if text(d, "bundle")? != target.bundle {
        return Err("conflict: stale SDK bundle, request the current guide".into());
    }
    let runtime = target
        .runtime
        .ok_or("choose runtime from guide before staging")?;
    if target.language == "browser" && browser.is_none() {
        return Err("missing browser".into());
    }
    let area = area(project, "sdk-")?;
    for (name, data) in target.files {
        use std::io::Write;
        fs::File::create_new(area.path().join(name))?.write_all(data.as_bytes())?;
    }
    let digest = tree(area.path(), None)?;
    let id = Project::new_id()?;
    let mut item = json!({
        "workspace":id, "path":area.path(), "language":target.language,
        "runtime":runtime, "browser":browser, "bundle":target.bundle,
        "entry":target.entry, "files":target.file_names(), "digest":digest,
        "lifetime":LIFETIME, "producer":{"workspace":id,"entry":target.binding_entry}
    });
    if let Some(cx) = d.get("context") {
        item["context"] = cx.clone();
        item["producer"]["entry"] = json!(target.entry);
    }
    if let Some(name) = d.get("name") {
        item["name"] = name.clone();
        item["revision"] = json!(format!("ctx_{}", Project::new_id()?));
    }
    if !state.try_put("workspace", &id, &item)? {
        return Err("workspace identity conflict".into());
    }
    // mingw and msbuild cannot reliably build from a verbatim working directory.
    // keep the canonical identity in state and shorten only a verified client path.
    #[cfg(windows)]
    let item = {
        let mut item = item;
        if let Some(raw) = item["path"].as_str().and_then(|p| p.strip_prefix(r"\\?\")) {
            let path = match raw.strip_prefix(r"UNC\") {
                Some(share) => PathBuf::from(format!(r"\\{share}")),
                None => PathBuf::from(raw),
            };
            if path.is_absolute() && path.canonicalize().ok().as_deref() == Some(area.path()) {
                item["path"] = json!(path);
            }
        }
        item
    };
    let _ = area.keep();
    Ok(complete(item))
}

pub(super) fn edit_context(c: &super::host::Config, state: &State, d: &Value) -> Result<Value> {
    let mut item = state.named(text(d, "name")?)?.ok_or("unknown workspace")?;
    let revision = text(d, "revision")?;
    if item["revision"] != revision {
        return Err("conflict: context changed".into());
    }
    let mut details = item.clone();
    details["context"] = d["context"].clone();
    if details["browser"].is_null() {
        details.as_object_mut().unwrap().remove("browser");
    }
    let v = super::binding::context::preview(c, &details)?;
    if v["status"] != "complete" {
        return Ok(v);
    }
    item["context"] = v["data"]["context"].clone();
    item["revision"] = json!(format!("ctx_{}", Project::new_id()?));
    state.replace_workspace(&item, revision)?;
    Ok(complete(
        json!({"name":item["name"],"revision":item["revision"],"context":item["context"]}),
    ))
}

pub(super) fn replay(state: &State, reply: &mut Value) -> Result<()> {
    if let Some(id) = reply["data"]["workspace"].as_str()
        && let Some(item) = state.get("workspace", id)?.filter(|v| location(v).is_ok())
    {
        if item["bundle"] != reply["data"]["bundle"] {
            return Err("workspace identity conflict".into());
        }
    } else if reply["data"]["workspace"].is_string() {
        reply["data"]["available"] = json!(false);
        reply["data"]["reason"] = json!("workspace unavailable, stage with a new request_id");
    }
    Ok(())
}

fn workspace(state: &State, producer: &Value) -> Result<(Value, PathBuf)> {
    only(producer, "workspace entry")?;
    let item = state
        .get("workspace", text(producer, "workspace")?)?
        .ok_or("workspace not found")?;
    let root = location(&item)?;
    let language = text(&item, "language")?;
    if sdk::bundle_digest(language)? != item["bundle"] {
        return Err("stale SDK bundle".into());
    }
    for (name, data) in sdk::bundle(language)? {
        if item["entry"] == *name {
            continue;
        }
        let file = root.join(name);
        let info = fs::symlink_metadata(&file)?;
        if !info.is_file()
            || info.len() != data.len() as u64
            || crate::inputs::file_digest(&file)? != format!("{:x}", Sha256::digest(data))
        {
            return Err("conflict: SDK helper changed".into());
        }
    }
    Ok((item, root))
}

pub(super) fn resolve(state: &State, producer: &Value) -> Result<(Value, PathBuf)> {
    let (item, root) = workspace(state, producer)?;
    let entry = Path::new(text(producer, "entry")?);
    if !entry
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err("invalid entry path".into());
    }
    let runtime = text(&item, "runtime")?;
    let file = root.join(entry);
    let expected = if item.get("context").is_some() {
        entry == Path::new(text(&item, "entry")?)
    } else {
        match runtime {
            "java" => entry == Path::new("Probe.class"),
            "dotnet" => entry.file_name().is_some_and(|n| n == "Probe.dll"),
            "executable" => entry == Path::new("probe") || entry == Path::new("probe.exe"),
            _ => entry == Path::new(text(&item, "entry")?),
        }
    };
    if !expected || !file.is_file() || file.canonicalize()? != file {
        return Err("missing or incompatible SDK entry, check the build guide".into());
    }
    Ok((item, file))
}

pub(super) fn fingerprint(state: &State, producer: &Value) -> Result<String> {
    let (_, root) = workspace(state, producer)?;
    tree(&root, None)
}

// the editable tree may be identical across a change of checkout or runtime.
fn review(item: &Value, digest: &str) -> Result<String> {
    if let Some(cx) = item.get("context") {
        let identity = crate::inputs::context_digest(&serde_json::from_value(cx.clone())?)?;
        return Ok(super::state::fingerprint(&json!([
            item["revision"],
            identity,
            digest
        ])));
    }
    Ok(digest.to_owned())
}

pub(super) fn binding_digest(state: &State, producer: &Value) -> Result<String> {
    let (item, root) = workspace(state, producer)?;
    review(&item, &tree(&root, None)?)
}

pub(super) fn private_copy(
    project: &Project,
    workload: &Path,
    digest: &str,
) -> Result<tempfile::TempDir> {
    let area = area(project, "probe-")?;
    if tree(
        workload.parent().ok_or("missing probe directory")?,
        Some(area.path()),
    )? != digest
    {
        return Err("stale_binding: workspace changed after admission".into());
    }
    Ok(area)
}

pub(super) fn snapshot(
    project: &Project,
    state: &State,
    producer: &Value,
    expected: &str,
) -> Result<(String, PathBuf)> {
    let (mut item, _) = resolve(state, producer)?;
    let runtime = text(&item, "runtime")?.to_owned();
    let root = location(&item)?;
    let area = area(project, "bound-")?;
    let copied = tree(&root, Some(area.path()))?;
    if review(&item, &copied)? != expected {
        return Err("conflict: workspace changed after review".into());
    }
    let workload = area.path().join(text(producer, "entry")?);
    let key = workload.to_str().ok_or("invalid snapshot path")?;
    item["path"] = json!(area.path());
    item["digest"] = json!(copied);
    if !state.try_put("snapshot", key, &item)? {
        return Err("snapshot identity conflict".into());
    }
    let _ = area.keep();
    Ok((runtime, workload))
}

pub(super) fn verified_snapshot(state: &State, workload: &Path) -> Result<Value> {
    let key = workload.to_str().ok_or("invalid snapshot path")?;
    let item = state.get("snapshot", key)?.ok_or("missing SDK snapshot")?;
    let root = location(&item)?;
    if tree(&root, None)? != item["digest"]
        || sdk::bundle_digest(text(&item, "language")?)? != item["bundle"]
    {
        return Err("conflict: stale SDK snapshot".into());
    }
    Ok(item)
}

pub(super) fn cleanup(state: &State, workload: &Path) -> Result<()> {
    let key = workload.to_str().ok_or("invalid snapshot path")?;
    let Some(item) = state.get("snapshot", key)? else {
        return Ok(());
    };
    let path = location(&item)?;
    fs::remove_dir_all(path)?;
    state.remove("snapshot", key)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frozen_imports_survive_edits_and_explicit_release() {
        let tmp = tempfile::tempdir().unwrap();
        let project = Project::create(tmp.path(), "p").unwrap();
        let mut state = State::writer(tmp.path(), Some(&project.binding())).unwrap();
        let mut args = json!({"request_id":"stage","action":"stage_sdk","details":{"language":"python","runtime":"python","bundle":"stale"}});
        assert!(stage(&project, &args, &state).is_err());
        args["details"]["bundle"] = json!(sdk::bundle_digest("python").unwrap());
        assert!(state.reserve("configure", &args).unwrap().is_none());
        let reply = stage(&project, &args, &state).unwrap();
        state.record("stage", &reply).unwrap();
        let p = &reply["data"]["producer"];
        let (_, file) = resolve(&state, p).unwrap();
        let root = file.parent().unwrap();
        #[cfg(windows)]
        {
            let path = reply["data"]["path"].as_str().unwrap();
            assert!(!path.starts_with(r"\\?\"));
            assert_eq!(Path::new(path).canonicalize().unwrap(), root);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(root).unwrap().permissions().mode() & 0o077, 0);
            let link = root.join("link");
            std::os::unix::fs::symlink(tmp.path(), &link).unwrap();
            assert!(fingerprint(&state, p).is_err());
            fs::remove_file(link).unwrap();
        }
        fs::write(&file, "edited").unwrap();
        let import = root.join("local.py");
        fs::write(&import, "original").unwrap();
        let mut recovered = state.reserve("configure", &args).unwrap().unwrap();
        replay(&state, &mut recovered).unwrap();
        assert_eq!(recovered, reply);
        assert_eq!(fs::read_to_string(&file).unwrap(), "edited");
        let digest = fingerprint(&state, p).unwrap();
        let (_, frozen) = snapshot(&project, &state, p, &digest).unwrap();
        fs::write(&import, "later").unwrap();
        assert!(snapshot(&project, &state, p, &digest).is_err());
        fs::write(root.join("hunin.py"), "changed helper").unwrap();
        assert!(resolve(&state, p).is_err());
        let release = json!({"action":"release_sdk","details":{"workspace":p["workspace"]}});
        let review = stage(&project, &release, &state).unwrap();
        assert_eq!(review["status"], "incomplete");
        assert!(file.is_file());
        stage(&project, &review["next"]["arguments"], &state).unwrap();
        assert!(!file.exists());
        replay(&state, &mut recovered).unwrap();
        assert_eq!(recovered["data"]["available"], false);
        let frozen_import = frozen.with_file_name("local.py");
        assert_eq!(fs::read_to_string(&frozen_import).unwrap(), "original");
        verified_snapshot(&state, &frozen).unwrap();
        fs::write(frozen_import, "changed").unwrap();
        assert!(verified_snapshot(&state, &frozen).is_err());
        cleanup(&state, &frozen).unwrap();
        assert!(!frozen.exists());
    }
}
