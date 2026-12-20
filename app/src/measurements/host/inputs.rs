use super::{Binding, Grant, PinnedInputs, Plan, Result, ensure};
use crate::{inputs::file_digest, measurements::condition_key};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

fn resolve_file(path: &Path, roots: &[PathBuf]) -> Result<PathBuf> {
    let resolved = path.canonicalize()?;
    ensure(
        path.is_absolute() && roots.iter().any(|r| resolved.starts_with(r)) && resolved.is_file(),
        "outside protected files",
    )?;
    Ok(resolved)
}

impl Grant {
    pub(super) fn pin_inputs(&mut self) -> Result<PinnedInputs> {
        for root in &mut self.protected_roots {
            ensure(root.is_absolute() && root.is_dir(), "approved root")?;
            *root = root.canonicalize()?;
        }
        if let Plan::Native(plan) = &mut self.plan {
            ensure(plan.directory.is_absolute(), "absolute working directory")?;
            plan.directory = plan.directory.canonicalize()?;
        }
        self.files()?
            .into_iter()
            .map(|(role, path)| {
                let resolved = resolve_file(path, &self.protected_roots)?;
                let digest = file_digest(&resolved)?;
                Ok((role, (resolved, digest)))
            })
            .collect()
    }

    fn files<'a>(&'a self) -> Result<BTreeMap<String, &'a Path>> {
        let mut files = BTreeMap::new();
        let mut pin = |k: &str, p: &'a Path| {
            files.insert(k.to_string(), p);
        };
        match &self.plan {
            Plan::Probe(plan) => {
                pin("runtime", &plan.executable);
                pin("driver", &plan.workload);
                if let Some(p) = &plan.xdebug_extension {
                    pin("xdebug", p);
                }
                if let Some(b) = &plan.browser {
                    pin("browser", &b.executable);
                    if let Some(p) = &b.driver {
                        pin("browser_driver", p);
                    }
                    #[cfg(target_os = "macos")]
                    {
                        if let Some(p) = &b.babel_node {
                            pin("babel", p);
                        }
                        for (i, p) in b.safari_scripts.iter().enumerate() {
                            pin(&format!("script{i}"), p);
                        }
                        if let Some(p) = &b.babel_root {
                            self.directory(p)?;
                        }
                    }
                }
            }
            Plan::Capture {
                runtime: _,
                executable,
                workload,
                xdebug_extension,
            } => {
                pin("runtime", executable);
                pin("driver", workload);
                if let Some(p) = xdebug_extension {
                    pin("xdebug", p);
                }
            }
            Plan::Native(plan) => {
                pin("driver", &plan.executable);
                self.directory(&plan.directory)?;
                #[cfg(windows)]
                if let Some(p) = &plan.pdb {
                    pin("pdb", p);
                }
            }
            Plan::Import(_) => {}
        };
        for (role, p) in &self.inputs {
            ensure(
                condition_key(role) && !files.contains_key(role),
                "input condition role",
            )?;
            files.insert(role.clone(), p.as_path());
        }
        Ok(files)
    }

    fn directory(&self, path: &Path) -> Result<()> {
        ensure(
            path.is_absolute()
                && path.canonicalize()? == path
                && path.is_dir()
                && self.protected_roots.iter().any(|r| path.starts_with(r)),
            "unprotected working directory",
        )
    }
}

impl Binding {
    pub(super) fn verify(&self) -> Result<()> {
        if let Plan::Probe(plan) = &self.grant.plan
            && let Some(cx) = &plan.context
        {
            cx.environment()?;
            ensure(
                self.descriptor["context_sha256"] == crate::inputs::context_digest(cx)?,
                "stale context inputs",
            )?;
        }
        for (role, path) in self.grant.files()? {
            let resolved = resolve_file(path, &self.grant.protected_roots)?;
            let (approved, digest) = &self.pinned[&role];
            ensure(
                approved == &resolved && *digest == file_digest(&resolved)?,
                "stale file identity",
            )?;
        }
        Ok(())
    }
}
