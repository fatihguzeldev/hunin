//! xctrace is the owned observer. Its target may be a borrowed process.
use super::{Instance, sample};
use crate::{
    plan::file_binding,
    stream::{Emit, Source, original},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    ffi::CString,
    fs::File,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

pub(crate) fn executable() -> PathBuf {
    let dir = std::env::var_os("DEVELOPER_DIR")
        .map(PathBuf::from)
        .or_else(|| std::fs::read_link("/var/db/xcode_select_link").ok())
        .unwrap_or_else(|| PathBuf::from("/Applications/Xcode.app/Contents/Developer"));
    dir.join("usr/bin/xctrace")
}

unsafe extern "C" {
    fn notify_register_file_descriptor(
        name: *const libc::c_char,
        fd: *mut i32,
        flags: i32,
        token: *mut i32,
    ) -> u32;
    fn notify_cancel(token: i32) -> u32;
}
// libnotify owns the descriptor and closes it when the last token is cancelled.
struct Notification {
    fd: i32,
    token: i32,
}
impl Notification {
    fn register(name: &str) -> Result<Self> {
        let name = CString::new(name)?;
        let mut n = Self { fd: -1, token: -1 };
        let status =
            unsafe { notify_register_file_descriptor(name.as_ptr(), &mut n.fd, 0, &mut n.token) };
        ensure!(
            status == 0 && n.fd >= 0,
            "trace notification registration failed: {status}"
        );
        ensure!(
            unsafe { libc::fcntl(n.fd, libc::F_SETFD, libc::FD_CLOEXEC) } >= 0,
            "trace close-on-exec failed"
        );
        Ok(n)
    }
    fn received(&self) -> Result<bool> {
        let mut p = libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let n = unsafe { libc::poll(&mut p, 1, 0) };
        if n == 0 {
            return Ok(false);
        }
        ensure!(
            n > 0 && p.revents & libc::POLLIN != 0,
            "lost trace notification channel"
        );
        let mut token = [0u8; 4];
        ensure!(
            unsafe { libc::read(self.fd, token.as_mut_ptr().cast(), 4) } == 4,
            "short trace notification"
        );
        ensure!(
            i32::from_be_bytes(token) == self.token || i32::from_ne_bytes(token) == self.token,
            "wrong trace session"
        );
        Ok(true)
    }
}
impl Drop for Notification {
    fn drop(&mut self) {
        if self.token >= 0 {
            unsafe {
                notify_cancel(self.token);
            }
        }
    }
}

struct Tool(Child);
impl Tool {
    fn command(binding: &Value) -> Result<Command> {
        let path = Path::new(binding["path"].as_str().context("missing tool binding")?);
        ensure!(
            file_binding(path)? == *binding,
            "xctrace changed since preview"
        );
        Ok(Command::new(path))
    }
    fn run(mut c: Command, dir: &Path) -> Result<Self> {
        let log = File::options()
            .create(true)
            .append(true)
            .open(dir.join("tool.log"))?;
        Ok(Self(
            c.stdin(Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log)
                .current_dir(dir)
                .spawn()?,
        ))
    }
    fn wait(&mut self, deadline: Instant) -> Result<()> {
        loop {
            if let Some(s) = self.0.try_wait()? {
                ensure!(s.success(), "Instruments tool failed: {s}");
                return Ok(());
            }
            ensure!(Instant::now() < deadline, "Instruments tool deadline");
            thread::sleep(Duration::from_millis(20));
        }
    }
    fn interrupt(&mut self) -> Result<()> {
        // This unreaped child cannot have its PID reused. Never signal the target.
        if self.0.try_wait()?.is_none()
            && unsafe { libc::kill(self.0.id() as i32, libc::SIGINT) } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
}
impl Drop for Tool {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) && self.0.kill().is_ok() {
            let _ = self.0.wait();
        }
    }
}

pub(crate) struct Instruments {
    index: usize,
    tool: Tool,
    signal: Notification,
    dir: TempDir,
    instance: Instance,
    mode: String,
    binding: Value,
    ready: bool,
    failed: Option<Instant>,
    started: Instant,
}
impl Instruments {
    pub fn arm(
        sources: &mut [Source],
        instance: Option<&Instance>,
        actual: &Value,
    ) -> Option<Self> {
        let index = sources
            .iter()
            .position(|s| s.enabled && s.id == "macos.instruments")?;
        match Self::start(index, instance, actual) {
            Ok(tool) => Some(tool),
            Err(e) => {
                sources[index].reject(e);
                None
            }
        }
    }
    fn start(index: usize, instance: Option<&Instance>, actual: &Value) -> Result<Self> {
        let instance = instance
            .context("missing Instruments target lifetime")?
            .clone();
        let mode = actual["effects"]["instruments"]["mode"]
            .as_str()
            .context("missing Instruments mode")?
            .to_owned();
        let binding = &actual["binding"]["xctrace"];
        let dir = tempfile::Builder::new().prefix("hunin-xc-").tempdir()?;
        let name = format!(
            "org.hunin.trace.{}.{}",
            std::process::id(),
            dir.path().file_name().unwrap().to_string_lossy()
        );
        let signal = Notification::register(&name)?;
        let mut cmd = Tool::command(binding)?;
        let template = actual["effects"]["instruments"]["template"]
            .as_str()
            .context("missing Instruments template")?;
        cmd.args(["record", "--template", template, "--attach"])
            .arg(instance.pid.to_string())
            .args([
                "--output",
                "run.trace",
                "--notify-tracing-started",
                &name,
                "--time-limit",
                "60s",
                "--no-prompt",
            ]);
        let extra: &[&str] = match mode.as_str() {
            "metal" => &[
                "Metal GPU Counters",
                "Metal Resource Events",
                "Metal Application",
            ],
            "system" => &[
                "Thread Activity",
                "Virtual Memory Trace",
                "System Call Trace",
                "Filesystem Activity",
                "Network Connections",
            ],
            _ => &[],
        };
        for instrument in extra {
            cmd.args(["--instrument", instrument]);
        }
        instance.verify(&sample(instance.pid)?.instance)?;
        let tool = Tool::run(cmd, dir.path())?;
        Ok(Self {
            index,
            tool,
            signal,
            dir,
            instance,
            mode,
            binding: binding.clone(),
            ready: false,
            failed: None,
            started: Instant::now(),
        })
    }
    fn check(&mut self) -> Result<bool> {
        if let Some(status) = self.tool.0.try_wait()? {
            anyhow::bail!("xctrace ended before observation stop: {status}");
        }
        if !self.ready {
            ensure!(
                self.started.elapsed() < Duration::from_secs(30),
                "xctrace readiness timeout"
            );
            if self.signal.received()? {
                self.instance.verify(&sample(self.instance.pid)?.instance)?;
                self.ready = true;
            }
        }
        Ok(self.ready)
    }
    pub fn poll(&mut self, sources: &mut [Source], at: u64, emit: &mut Emit) -> bool {
        if let Some(failed) = self.failed {
            if failed.elapsed() >= Duration::from_secs(2)
                && matches!(self.tool.0.try_wait(), Ok(None))
            {
                let _ = self.tool.0.kill();
            }
            return true;
        }
        let was = self.ready;
        match self.check() {
            Ok(ready) => {
                if ready && !was {
                    sources[self.index].publish(json!({"kind":"instruments.ready","target":self.instance.id(),"time_ns":at,"mode":self.mode}),at,emit);
                }
                ready
            }
            Err(e) => {
                self.failed = Some(Instant::now());
                sources[self.index].reject(e);
                if let Err(e) = self.tool.interrupt() {
                    sources[self.index].reject(e);
                }
                true
            }
        }
    }
    fn export(&self, xpath: Option<&str>, output: &str, deadline: Instant) -> Result<Vec<u8>> {
        ensure!(Instant::now() < deadline, "Instruments export deadline");
        let mut cmd = Tool::command(&self.binding)?;
        cmd.args(["export", "--input", "run.trace", "--output", output]);
        if let Some(expression) = xpath {
            cmd.args(["--xpath", expression]);
        } else {
            cmd.arg("--toc");
        }
        Tool::run(cmd, self.dir.path())?.wait(deadline)?;
        let (bytes, large) = original(&self.dir.path().join(output), 64 << 20)?;
        ensure!(!large, "Instruments XML exceeds 64 MiB");
        Ok(bytes)
    }
    fn archive(
        &self,
        source: &mut Source,
        at: u64,
        emit: &mut Emit,
        deadline: Instant,
    ) -> Result<()> {
        let mut zip = Command::new("/usr/bin/ditto");
        zip.args(["-c", "-k", "--keepParent", "run.trace", "run.zip"]);
        Tool::run(zip, self.dir.path())?.wait(deadline)?;
        let (raw, large) = original(&self.dir.path().join("run.zip"), 64 << 20)?;
        ensure!(!large, "Instruments bundle exceeds 64 MiB");
        source.publish(json!({"artifact":{"format":"instruments-trace-zip","base64":STANDARD.encode(raw),"raw_only":true}}),at,emit);
        Ok(())
    }
    fn save(&self, source: &mut Source, at: u64, emit: &mut Emit, deadline: Instant) -> Result<()> {
        if let Err(err) = self.archive(source, at, emit, deadline) {
            source.reject(format!("Instruments bundle retention failed: {err}"));
        }
        // A pid in a TOC cannot establish the lifetime that was attached.
        // Keep the original but do not project it onto an unverified target.
        if !self.ready {
            return Ok(());
        }
        let toc = self.export(None, "toc.xml", deadline)?;
        source.publish(json!({"artifact":{"format":"instruments-toc","base64":STANDARD.encode(&toc),"raw_only":true}}),at,emit);
        let doc = roxmltree::Document::parse(std::str::from_utf8(&toc)?)?;
        let runs = doc
            .root_element()
            .children()
            .filter(|c| c.has_tag_name("run"))
            .collect::<Vec<_>>();
        ensure!(runs.len() == 1, "unexpected Instruments run count");
        let run = runs[0];
        let pid = run
            .descendants()
            .find(|n| {
                n.has_tag_name("process") && n.parent().is_some_and(|p| p.has_tag_name("target"))
            })
            .and_then(|p| p.attribute("pid"))
            .context("missing trace target")?;
        ensure!(
            pid.parse::<u32>()? == self.instance.pid,
            "Instruments target mismatch"
        );
        let data = run
            .children()
            .find(|c| c.has_tag_name("data"))
            .context("missing Instruments data")?;
        let tables = data
            .children()
            .filter(|n| n.has_tag_name("table"))
            .map(|n| n.attribute("schema").unwrap_or(""))
            .collect::<Vec<_>>();
        let bindings = json!({"tables":tables,"target":self.instance.id()});
        let mut publish = |expr: &str, file: &str, format: &str| {
            let data = match self.export(Some(expr), file, deadline) {
                Ok(data) => data,
                Err(e) => {
                    source.reject(format!("Instruments export {file} failed: {e}"));
                    return;
                }
            };
            source.publish(json!({"artifact":{"format":format,"base64":STANDARD.encode(data),"bindings":bindings}}),at,emit);
        };
        if self.mode == "metal" {
            publish(
                "//table[@schema='gpu-counter-info' or @schema='gpu-counter-value' or @schema='metal-application-command-buffer-submissions' or @schema='metal-application-encoders-list' or @schema='metal-gpu-counter-intervals' or @schema='metal-gpu-counter-profile' or @schema='metal-resource-allocations' or @schema='metal-command-buffer-completed' or @schema='metal-application-intervals' or @schema='metal-object-label' or @schema='metal-command-buffer-to-accelerator-id' or @schema='metal-residency-set-interval']",
                "metal.xml",
                "metal-xml",
            );
        } else {
            publish(
                "//table[@schema='time-profile']",
                "time.xml",
                "instruments-xml",
            );
            if self.mode == "counters" {
                ensure!(
                    tables.contains(&"kdebug-counters-with-time-sample"),
                    "CPU counter sampling table unavailable"
                );
                for table in [
                    "kdebug-counters-with-time-sample",
                    "kdebug-counters-with-kdebug-sample",
                    "CounterMetricByThread",
                    "CounterMetricByCore",
                    "CounterMetricAggregatedForProcess",
                    "MetricAggregationForProcess",
                    "MetricTableForThread",
                    "CountingModeSamples",
                ] {
                    if tables.contains(&table) {
                        publish(
                            &format!("//table[@schema='{table}']"),
                            &format!("{table}.xml"),
                            "instruments-xml",
                        );
                    }
                }
            }
            if self.mode == "system" {
                let mut count = 0;
                for (i, schema) in tables.iter().enumerate() {
                    if [
                        "thread-state",
                        "virtual-memory",
                        "ThreadActivity",
                        "FsSyscall",
                        "NetworkConnectionStats",
                        "thread-activity",
                        "system-call",
                        "syscall",
                        "file-activity",
                        "network-connection",
                        "context-switch",
                        "file-access",
                        "disk-io",
                    ]
                    .contains(schema)
                        || schema.starts_with("network-connection-")
                    {
                        count += 1;
                        ensure!(count <= 20, "too many system instrument tables");
                        publish(
                            &format!("//trace-toc/run/data/table[{}]", i + 1),
                            &format!("system-{i}.xml"),
                            "instruments-xml",
                        );
                    }
                }
                ensure!(count > 0, "expected scheduler or I/O tables unavailable");
            }
        }
        Ok(())
    }
    pub fn close(mut self, sources: &mut [Source], at: u64, emit: &mut Emit) {
        let deadline = Instant::now() + Duration::from_secs(90);
        let source = &mut sources[self.index];
        if !self.ready {
            source.reject("target never observed ready under Instruments")
        }
        if self.failed.is_none()
            && let Err(e) = self.tool.interrupt()
        {
            source.reject(e);
        }
        if let Err(e) = self.tool.wait(deadline) {
            source.reject(e);
        }
        if self.tool.0.try_wait().ok().flatten().is_some()
            && let Err(e) = self.save(source, at, emit, deadline)
        {
            source.reject(e);
        }
    }
}
