//! local paths, project selection and producer identity for one trusted integration.
use super::{Result, State, complete, text};
use crate::{
    direct::NativeCommand,
    probe::{Browser, ProbePlan},
};
use hunin_core::project::{Project, ProjectBinding};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Deserialize, serde::Serialize, Clone)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Producer {
    Probe(Box<ProbePlan>),
    Native(NativeCommand),
    Capture {
        capture: hunin_runtimes::RuntimeKind,
        executable: PathBuf,
        workload: PathBuf,
        xdebug_extension: Option<PathBuf>,
    },
    Import {
        parser: Value,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    #[serde(default = "default_root")]
    pub data_root: PathBuf,
    pub project: Option<String>,
    #[serde(default)]
    pub producers: BTreeMap<String, Producer>,
    #[serde(default)]
    pub runtimes: BTreeMap<String, PathBuf>,
    #[serde(default)]
    pub browsers: BTreeMap<String, Browser>,
    pub publisher: Option<String>,
}
fn default_root() -> PathBuf {
    // a missing home yields a relative path, rejected below.
    std::env::home_dir().unwrap_or_default().join(".hunin")
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let value = match path {
            Some(path) => hunin_core::knowledge::parse(&std::fs::read(path)?)?,
            None => json!({}),
        };
        if !value.is_object() {
            return Err("expected a sidecar settings object".into());
        }
        if value.get("probe").is_some() {
            return Err("use hunin run for a single probe or move probe to producers.<name> in mcp settings. register only with a trusted client that may run local code".into());
        }
        if value.get("grants").is_some() || value.get("targets").is_some() {
            return Err("legacy grants or targets are no longer supported. this integration can run local code and observe processes. review its scope before removing these fields".into());
        }
        let c: Self = serde_json::from_value(value)?;
        if !c.data_root.is_absolute() || c.data_root.is_symlink() {
            return Err("expected private absolute data root".into());
        }
        Ok(c)
    }
    pub fn allowed(&self, id: &str) -> bool {
        self.project.as_deref().is_none_or(|p| p == id)
    }
    pub fn projects(&self, a: &Value) -> Result<Value> {
        let page = Project::discover(&self.data_root, a["cursor"].as_str(), 32, |id| {
            self.allowed(id)
        })?;
        let mut projects = vec![];
        for id in page.items {
            projects.push(Project::discover_binding(&self.data_root, &id)?);
        }
        Ok(complete(
            json!({"projects":projects,"cursor":page.continuation}),
        ))
    }
    pub fn select(&self, a: &Value) -> Result<ProjectBinding> {
        if let Some(value) = a.get("project") {
            super::only(value, "project store_id location")?;
            let b: ProjectBinding = serde_json::from_value(value.clone())?;
            if !self.allowed(b.project_id()) {
                return Err("denied".into());
            }
            return Ok(b);
        }
        if let Some(id) = self.project.as_deref() {
            return Ok(Project::discover_binding(&self.data_root, id)?);
        }
        let p = Project::discover(&self.data_root, None, 2, |_| true)?;
        if p.items.len() != 1 {
            return Err("binding_required".into());
        }
        Ok(Project::discover_binding(&self.data_root, &p.items[0])?)
    }
    pub fn create(&self, a: &Value) -> Result<Value> {
        super::only(&a["details"], "id")?;
        let name = text(&a["details"], "id")?;
        if !self.allowed(name) || a.get("project").is_some() {
            return Err("denied".into());
        }
        let mut directory = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.recursive(true).create(&self.data_root)?;
        let mut s = State::writer(&self.data_root, None)?;
        if let Some(v) = s.reserve("configure", a)? {
            return Ok(v);
        }
        let id = text(a, "request_id")?;
        let p = match Project::create_new(&self.data_root, name) {
            Ok(p) => p,
            Err(e) => {
                let error = super::error(e.into());
                s.record(id, &error)?;
                return Ok(error);
            }
        };
        let reply = json!({"status":"committed","project":p.binding(),"view":p.revision()?.to_string(),"receipt":{"request_id":id,"action":"create_project"}});
        s.record(id, &reply)?;
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn creation_replays_the_original_store_only() {
        let root = tempfile::tempdir().unwrap();
        let config: Config = serde_json::from_value(json!({"data_root":root.path()})).unwrap();
        let create = || json!({"request_id":Project::new_id().unwrap(),"action":"create_project","details":{"id":"same"}});
        let a = create();
        let original = config.create(&a).unwrap();
        let b: ProjectBinding = serde_json::from_value(original["project"].clone()).unwrap();
        assert_eq!(
            config.create(&create()).unwrap()["error"]["code"],
            "conflict"
        );
        Project::retire(root.path(), &b, 0).unwrap();
        let replacement = config.create(&create()).unwrap();
        assert_ne!(original["project"], replacement["project"]);
        assert_eq!(config.create(&a).unwrap(), original);
        assert!(Project::open_bound(root.path(), &b).is_err());
    }
}
