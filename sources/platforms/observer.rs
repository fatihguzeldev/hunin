// sample reports aggregate wall stacks. Its child handle is never the
// application handle and is the only process this adapter may terminate.
use super::{Instance, sample};
use crate::sources::{Output, Provider};
use anyhow::{Result, bail, ensure};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(crate) fn native() -> Option<Provider> {
    cfg!(target_os="macos").then_some(Provider{
        id:"macos.sample",output:Output::File("sample.txt","macos-sample"),
        modes:&["launch","prepared","attach"],hold:false,
        scope:"root process wall stack counts by thread without per-sample time or CPU attribution",
        setup:"One /usr/bin/sample process for 1 s at 5 ms with -mayDie and -fullPaths. Starts after binding. May pause the target. Requires stack access. Up to 3 s to finalize after target exit. Explicit dSYM Contents/Resources/DWARF files in inputs supply build-matched source locations up to 32 MiB total."
    })
}
pub(crate) struct Observer {
    child: Child,
    started: Instant,
    instance: Instance,
    pub verified: bool,
}
impl Observer {
    pub fn start(instance: &Instance, dir: &Path) -> Result<Self> {
        let current = sample(instance.pid)?.instance;
        instance.verify(&current)?;
        let child = Command::new("/usr/bin/sample")
            .arg(instance.pid.to_string())
            .args(["1", "5", "-mayDie", "-fullPaths", "-file"])
            .arg(dir.join("sample.txt"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create_new(dir.join("sample-error"))?)
            .spawn()?;
        Ok(Self {
            child,
            started: Instant::now(),
            instance: current,
            verified: false,
        })
    }
    pub fn poll(&mut self) -> Result<bool> {
        if self.verified {
            return Ok(true);
        }
        if let Some(status) = self.child.try_wait()? {
            ensure!(status.success(), "sample failed or denied: {status}");
            // A completed report and the same live instance provide the
            // closing lifetime check. A -mayDie report can outlive the task.
            if let Ok(after) = sample(self.instance.pid) {
                self.instance.verify(&after.instance)?;
                self.verified = true;
            }
            return Ok(true);
        }
        ensure!(
            self.started.elapsed() < Duration::from_secs(10),
            "sample deadline elapsed"
        );
        Ok(false)
    }
    pub fn close(&mut self, exited: bool) -> Result<()> {
        let start = Instant::now();
        if !exited && !self.verified {
            self.instance.verify(&sample(self.instance.pid)?.instance)?;
        }
        while !self.poll()? {
            if !exited || start.elapsed() > Duration::from_secs(3) {
                bail!("observer stopped before report")
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}
impl Drop for Observer {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) && self.child.kill().is_ok() {
            let _ = self.child.wait();
        }
    }
}

// Only explicit regular files within dSYM bundles may supply extra code
// locations. Do not follow a report path or search the host for a UUID.
#[cfg(target_os = "macos")]
pub(crate) fn debug_bindings(
    inputs: &serde_json::Value,
    count: usize,
    verified_target: Option<&str>,
    pid: u32,
) -> Option<serde_json::Value> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::json;
    use sha2::{Digest, Sha256};
    let mut remaining = 32u64 << 20;
    let mut files = Vec::new();
    for input in inputs.as_array()?.iter().take(count) {
        let Some(path) = input["path"].as_str().map(Path::new) else {
            continue;
        };
        if !path.parent().is_some_and(|p| {
            p.ends_with("Contents/Resources/DWARF")
                && p.ancestors()
                    .nth(3)
                    .and_then(Path::extension)
                    .is_some_and(|e| e == "dSYM")
        }) {
            continue;
        }
        let mut meta = input.clone();
        if input["bytes"].as_u64().is_some_and(|n| n <= remaining)
            && let Ok((bytes, false)) = crate::stream::original(path, remaining)
            && input["sha256"] == format!("{:x}", Sha256::digest(&bytes))
        {
            remaining -= bytes.len() as u64;
            meta["base64"] = json!(STANDARD.encode(bytes));
        }
        files.push(meta);
    }
    let mut bindings = json!({"pid":pid,"target":verified_target});
    if !files.is_empty() {
        bindings["dsym"] = json!(files);
    }
    Some(bindings)
}
