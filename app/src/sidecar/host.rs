//! host policy lives outside the project. re-read it at each authorization
//! boundary, including dispatch by a detached owner.
use super::{Result, State, complete, text};
use crate::{
    direct::NativeCommand,
    probe::{Browser, ProbePlan},
};
use hunin_core::project::{Project, ProjectBinding};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Deserialize, Clone)]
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
    pub data_root: PathBuf,
    pub project: Option<String>,
    #[serde(default)]
    pub grants: BTreeSet<String>,
    #[serde(default)]
    pub producers: BTreeMap<String, Producer>,
    #[serde(default)]
    pub runtimes: BTreeMap<String, PathBuf>,
    #[serde(default)]
    pub browsers: BTreeMap<String, Browser>,
    #[serde(default)]
    pub targets: Vec<Value>,
    pub publisher: Option<String>,
}
impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let value = hunin_core::knowledge::parse(&std::fs::read(path)?)?;
        let c: Self = serde_json::from_value(value)?;
        if !c.data_root.is_absolute() || c.data_root.is_symlink() {
            return Err("expected private absolute data root".into());
        }
        Ok(c)
    }
    pub fn permits(&self, name: &str, action: &str) -> bool {
        self.grants.contains("*")
            || self.grants.contains(name)
            || self.grants.contains(&format!("{name}.{action}"))
    }
    pub fn authorize(&self, name: &str, a: &Value) -> Result<()> {
        let action = super::tools::action(name, a)?.unwrap_or("");
        if !self.permits(name, action) {
            return Err("denied".into());
        }
        if name == "hunin_plan" && a["verify_inputs"] == true && !self.permits("verify_inputs", "")
        {
            return Err("denied".into());
        }
        Ok(())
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
        std::fs::create_dir_all(&self.data_root)?;
        let mut s = State::writer(&self.data_root, None)?;
        if let Some(v) = s.reserve("hunin_configure", a)? {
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
    fn grants_follow_the_tool_discriminator_and_default_action() {
        let config: Config = serde_json::from_value(json!({
            "data_root":".",
            "grants":["hunin_open.detail","hunin_save.note","hunin_measure.observe"]
        }))
        .unwrap();
        for (name, args) in [
            ("hunin_open", json!({})),
            ("hunin_open", json!({"action":"detail"})),
            ("hunin_save", json!({"kind":"note"})),
            ("hunin_measure", json!({"intent":{"kind":"observe"}})),
        ] {
            config.authorize(name, &args).unwrap();
        }
        for (name, args) in [
            ("hunin_open", json!({"action":"records"})),
            ("hunin_save", json!({"kind":"method"})),
            ("hunin_measure", json!({"intent":{"kind":"one_off"}})),
        ] {
            assert!(config.authorize(name, &args).is_err());
        }
    }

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
