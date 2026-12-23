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
        setup:"One /usr/bin/sample process for 1 s at 5 ms with -mayDie and -fullPaths. Starts after binding. May pause the target. Requires stack access. Up to 3 s to finalize after target exit."
    })
}
pub(crate) struct Observer {
    child: Child,
    started: Instant,
    instance: Instance,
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
        })
    }
    pub fn poll(&mut self) -> Result<bool> {
        if let Some(status) = self.child.try_wait()? {
            ensure!(status.success(), "sample failed or denied: {status}");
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
        if !exited {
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
