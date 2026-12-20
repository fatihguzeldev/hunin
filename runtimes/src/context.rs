//! local project inputs shared by sdk and command launches.
pub mod compiled;
pub mod loader;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Context {
    pub root: PathBuf,
    pub target: Option<PathBuf>,
    pub directory: Option<PathBuf>,
    pub executable: Option<PathBuf>,
    pub sources: Vec<PathBuf>,
    pub libraries: Vec<PathBuf>,
    pub inputs: Vec<PathBuf>,
    pub env: Vec<String>,
    pub config: Option<PathBuf>,
    pub bootstrap: Option<PathBuf>,
    pub modules: BTreeMap<String, PathBuf>,
    pub compiler: Option<PathBuf>,
    pub build: Vec<String>,
    pub build_args: Vec<String>,
    pub xdebug_extension: Option<PathBuf>,
}

fn path(root: &Path, value: &mut PathBuf) -> Result<()> {
    if value.as_os_str().is_empty() {
        return Err(Error("empty context path".into()));
    }
    *value = root.join(&*value);
    if !value.is_absolute() || !value.try_exists().map_err(|e| Error(e.to_string()))? {
        return Err(Error(format!("missing context path: {}", value.display())));
    }
    Ok(())
}

impl Context {
    /// resolve relative paths once against the selected target. keep interpreter
    /// symlinks intact because they select a virtual environment.
    pub fn resolve_paths(&mut self) -> Result<()> {
        if !self.root.is_absolute() || !self.root.is_dir() {
            return Err(Error(
                "context root must be an existing absolute directory".into(),
            ));
        }
        if let Some(target) = self.target.take() {
            if target.as_os_str().is_empty()
                || !target
                    .components()
                    .all(|v| matches!(v, Component::Normal(_) | Component::CurDir))
            {
                return Err(Error(
                    "expected a target relative to the project root".into(),
                ));
            }
            let chosen = self.root.join(target);
            if !chosen.is_dir()
                || !chosen
                    .canonicalize()
                    .map_err(|e| Error(e.to_string()))?
                    .starts_with(self.root.canonicalize().map_err(|e| Error(e.to_string()))?)
            {
                return Err(Error(
                    "target is outside project root or unavailable".into(),
                ));
            }
            self.root = chosen;
        }
        for p in self
            .sources
            .iter_mut()
            .chain(&mut self.libraries)
            .chain(&mut self.inputs)
            .chain(self.modules.values_mut())
            .chain(&mut self.config)
            .chain(&mut self.bootstrap)
            .chain(&mut self.executable)
            .chain(&mut self.compiler)
            .chain(&mut self.directory)
            .chain(&mut self.xdebug_extension)
        {
            path(&self.root, p)?;
        }
        if !self.cwd().is_dir()
            || self
                .inputs
                .iter()
                .chain(self.modules.values())
                .chain(&self.bootstrap)
                .chain(&self.config)
                .chain(&self.xdebug_extension)
                .chain(&self.compiler)
                .chain(&self.executable)
                .any(|p| !p.is_file())
        {
            return Err(Error("invalid context directory or input file".into()));
        }
        for name in &self.env {
            if name.is_empty()
                || name.to_ascii_uppercase().starts_with("HUNIN_")
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(Error("invalid or reserved environment name".into()));
            }
        }
        Ok(())
    }

    pub fn cwd(&self) -> &Path {
        self.directory.as_deref().unwrap_or(&self.root)
    }

    /// expand selected names only in the process launching the workload.
    pub fn environment(&self) -> Result<BTreeMap<String, String>> {
        let mut vars = BTreeMap::new();
        for key in [
            "PATH",
            "HOME",
            "TMPDIR",
            "TEMP",
            "TMP",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
            "SystemDrive",
            "LANG",
        ] {
            if let Ok(value) = std::env::var(key) {
                vars.insert(key.to_owned(), value);
            }
        }
        for name in &self.env {
            let value = std::env::var(name)
                .map_err(|_| Error(format!("missing environment variable {name}")))?;
            vars.insert(name.clone(), value);
        }
        vars.insert(
            "HUNIN_PROJECT".into(),
            self.root
                .to_str()
                .ok_or_else(|| Error("expected utf8 context root".into()))?
                .to_string(),
        );
        Ok(vars)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_controls_resolution_and_does_not_change_on_reuse() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_owned();
        std::fs::create_dir(root.join("worker")).unwrap();
        std::fs::write(root.join("worker/file"), "").unwrap();
        let mut cx = Context {
            root: root.clone(),
            target: Some("worker".into()),
            inputs: vec!["file".into()],
            ..Default::default()
        };
        cx.resolve_paths().unwrap();
        cx.resolve_paths().unwrap();
        assert_eq!(cx.inputs[0], root.join("worker/file"));
        cx.env.push("hunin_control_token".into());
        assert!(cx.resolve_paths().is_err());
        cx.target = Some("..".into());
        cx.env.clear();
        assert!(cx.resolve_paths().is_err());
    }
}
