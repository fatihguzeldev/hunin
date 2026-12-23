//! The handle, never a remembered PID or path from evidence, authorizes the
//! final wait. Late files are inventoried without interpreting or publishing them.
use crate::{
    sources::{Output, provider},
    stream::{Source, original},
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Child,
};

pub enum Lifecycle {
    Dispatch(Value),
    Observing(Value),
    /// Last serialized decision before opening a prepared workload's gate.
    Releasing,
    Pending(Cleanup),
}

/// A command beat the release decision. Poll it before attempting release again.
#[derive(Debug)]
pub struct ControlQueued;
impl std::fmt::Display for ControlQueued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("control queued before release")
    }
}
impl std::error::Error for ControlQueued {}

pub struct Cleanup {
    child: Child,
    path: PathBuf,
    identity: Value,
    expected: Vec<Value>,
}

pub(crate) fn directory(path: &Path) -> Result<Value> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_dir(), "invalid working directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(json!([meta.dev(), meta.ino()]))
    }
    #[cfg(not(unix))]
    Ok(json!(meta.created()?))
}

pub(crate) fn outputs(sources: &[Source]) -> Vec<Value> {
    sources
        .iter()
        .filter(|s| s.enabled && s.id != "macos.sample")
        .filter_map(|s| {
            let Output::File(file, format) = provider(&s.id)?.output else {
                return None;
            };
            Some(json!({"source":s.id,"file":file,"format":format}))
        })
        .collect()
}

impl Cleanup {
    pub(crate) fn new(child: Child, path: PathBuf, identity: Value, expected: Vec<Value>) -> Self {
        Self {
            child,
            path,
            identity,
            expected,
        }
    }

    fn files(&self) -> Result<Vec<Value>> {
        ensure!(
            directory(&self.path)? == self.identity,
            "working directory changed"
        );
        let mut expected = self.expected.clone();
        if let Some(primary) = expected.iter().find(|p| p["source"] == "node.cpu").cloned() {
            for (index, item) in self.path.read_dir()?.enumerate() {
                ensure!(index < 1024, "too many late working files");
                let name = item?.file_name();
                let Some(name) = name.to_str() else { continue };
                if name != "0.cpuprofile"
                    && name
                        .strip_suffix(".cpuprofile")
                        .is_some_and(|n| n.parse::<u64>().is_ok())
                {
                    ensure!(expected.len() < 128, "late worker profile limit");
                    let mut worker = primary.clone();
                    worker["file"] = json!(name);
                    expected.push(worker);
                }
            }
        }
        let mut files = vec![];
        let mut budget = 64u64 << 20;
        for mut record in expected {
            let path = self.path.join(record["file"].as_str().unwrap());
            let meta = match path.symlink_metadata() {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            ensure!(meta.is_file(), "late output is not a regular file");
            if meta.len() == 0 {
                continue;
            }
            record["size"] = json!(meta.len());
            if meta.len() <= budget {
                let (bytes, truncated) = original(&path, budget)?;
                ensure!(
                    !truncated && bytes.len() as u64 == meta.len(),
                    "late file changed during inventory"
                );
                budget -= meta.len();
                record["sha256"] = json!(format!("{:x}", Sha256::digest(bytes)));
            } else {
                record["reason"] = json!("exceeds late output digest budget");
            }
            files.push(record);
        }
        Ok(files)
    }

    pub fn wait(mut self) -> Value {
        let mut report =
            json!({"status":"unconfirmed","directory":self.path,"target_exit_observed":false});
        let outcome = (|| -> Result<()> {
            self.child.wait()?;
            report["target_exit_observed"] = json!(true);
            let files = self.files()?;
            if files.is_empty() {
                ensure!(
                    directory(&self.path)? == self.identity,
                    "working directory changed"
                );
                fs::remove_dir_all(&self.path)?;
                report["status"] = json!("released");
            } else {
                report["status"] = json!("retained");
                report["late_files"] = json!(files);
                report["reason"] = json!(
                    "exit output arrived after closure. separate import required. interval may extend beyond observation"
                );
            }
            Ok(())
        })();
        if let Err(error) = outcome {
            report["reason"] = json!(error.to_string());
        }
        report
    }
}
