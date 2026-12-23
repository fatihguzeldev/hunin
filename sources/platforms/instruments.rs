//! xctrace is the owned observer. Its target may be a borrowed process.
use super::{Instance, sample};
use crate::{
    cleanup::directory,
    plan::file_binding,
    stream::{Emit, Source, original},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::File,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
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
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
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

// Keep observer files separate from launch inputs and exit-only profiles.
// Journal the location before spawning either the target or the observer.
pub(crate) struct Staging {
    dir: TempDir,
    identity: Value,
}
impl Staging {
    fn create() -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("hunin-xc-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let identity = directory(dir.path())?;
        Ok(Self { dir, identity })
    }
    fn directory(&self) -> Result<&Path> {
        ensure!(
            directory(self.dir.path())? == self.identity,
            "Instruments directory changed"
        );
        Ok(self.dir.path())
    }
    pub fn prepare(sources: &mut [Source], mut work: Value) -> Result<(Value, Option<Self>)> {
        let Some(source) = sources
            .iter_mut()
            .find(|s| s.enabled && s.id == "macos.instruments")
        else {
            return Ok((work, None));
        };
        match Self::create() {
            Ok(staging) => {
                work["instruments"] =
                    json!({"directory":staging.dir.path(),"directory_identity":staging.identity});
                Ok((work, Some(staging)))
            }
            Err(error) => {
                source.reject(&error);
                if source.failed_required() {
                    return Err(error);
                }
                source.enabled = false;
                Ok((work, None))
            }
        }
    }
}
impl Drop for Staging {
    fn drop(&mut self) {
        // Before arming, even a preparation error must leave a path
        // replacement alone. Once armed, only publication permits cleanup.
        if self.directory().is_err() {
            self.dir.disable_cleanup(true);
        }
    }
}

fn staged_bytes(path: &Path) -> Result<u64> {
    let mut remaining = 32_768usize;
    let mut dirs = vec![path.to_path_buf()];
    let mut bytes = 0u64;
    while let Some(dir) = dirs.pop() {
        for item in dir.read_dir()? {
            remaining = remaining.checked_sub(1).context("trace file count limit")?;
            let entry = item?;
            let meta = entry.metadata()?; // Does not follow symbolic links.
            if meta.is_dir() {
                dirs.push(entry.path());
            } else if meta.is_file() {
                bytes = bytes
                    .checked_add(meta.len())
                    .context("trace size overflow")?;
            }
        }
    }
    Ok(bytes)
}

#[test]
fn cancelled_preparation_leaves_a_replaced_directory_alone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = tempfile::tempdir_in(root.path())?;
    let path = dir.path().to_path_buf();
    let staging = Staging {
        identity: directory(&path)?,
        dir,
    };
    std::fs::rename(&path, root.path().join("old"))?;
    std::fs::create_dir(&path)?;
    std::fs::write(path.join("sentinel"), b"retained")?;
    drop(staging);
    assert_eq!(std::fs::read(path.join("sentinel"))?, b"retained");
    Ok(())
}

pub(crate) struct Instruments {
    index: usize,
    tool: Tool,
    signal: Notification,
    staging: Staging,
    instance: Instance,
    mode: String,
    tables: Vec<String>,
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
        staging: Option<Staging>,
    ) -> Option<Self> {
        let index = sources
            .iter()
            .position(|s| s.enabled && s.id == "macos.instruments")?;
        match Self::start(index, instance, actual, staging?) {
            Ok(tool) => Some(tool),
            Err(e) => {
                sources[index].reject(e);
                None
            }
        }
    }
    fn start(
        index: usize,
        instance: Option<&Instance>,
        actual: &Value,
        mut staging: Staging,
    ) -> Result<Self> {
        let instance = instance
            .context("missing Instruments target lifetime")?
            .clone();
        let mode = actual["effects"]["instruments"]["mode"]
            .as_str()
            .context("missing Instruments mode")?
            .to_owned();
        let tables = serde_json::from_value(actual["effects"]["instruments"]["tables"].clone())?;
        let binding = &actual["binding"]["xctrace"];
        let name = format!(
            "org.hunin.trace.{}.{}",
            std::process::id(),
            staging.dir.path().file_name().unwrap().to_string_lossy()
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
        let tool = Tool::run(cmd, staging.directory()?)?;
        staging.dir.disable_cleanup(true);
        Ok(Self {
            index,
            tool,
            signal,
            staging,
            instance,
            mode,
            tables,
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
        Tool::run(cmd, self.staging.directory()?)?.wait(deadline)?;
        let (bytes, large) = original(&self.staging.directory()?.join(output), 64 << 20)?;
        ensure!(!large, "Instruments XML exceeds 64 MiB");
        Ok(bytes)
    }
    fn archive(
        &self,
        source: &mut Source,
        start: Instant,
        emit: &mut Emit,
        deadline: Instant,
        report: &mut Value,
    ) -> Result<()> {
        ensure!(Instant::now() < deadline, "Instruments archive deadline");
        let mut zip = Command::new("/usr/bin/ditto");
        zip.args(["-c", "-k", "--keepParent", "run.trace", "run.zip"]);
        Tool::run(zip, self.staging.directory()?)?.wait(deadline)?;
        let (raw, large) = original(&self.staging.directory()?.join("run.zip"), 64 << 20)?;
        ensure!(
            !large && !raw.is_empty(),
            "empty Instruments archive or exceeds 64 MiB"
        );
        let row = json!({"artifact":{"format":"instruments-trace-zip","base64":STANDARD.encode(&raw),"raw_only":true}});
        if let Err(error) = source.try_publish(row, start.elapsed().as_nanos() as u64, emit) {
            report["archive"] = json!({"file":"run.zip","format":"instruments-trace-zip","size":raw.len(),"sha256":format!("{:x}",Sha256::digest(&raw))});
            return Err(error);
        }
        Ok(())
    }
    fn trace_tables(&self, toc: &[u8]) -> Result<Vec<String>> {
        let doc = roxmltree::Document::parse_with_options(
            std::str::from_utf8(toc)?,
            roxmltree::ParsingOptions {
                nodes_limit: 200_000,
                ..Default::default()
            },
        )?;
        ensure!(
            doc.root_element().has_tag_name("trace-toc"),
            "unexpected Instruments root"
        );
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
        Ok(data
            .children()
            .filter(|n| n.has_tag_name("table"))
            .map(|n| n.attribute("schema").unwrap_or("").to_owned())
            .collect::<Vec<_>>())
    }
    fn save(
        &self,
        source: &mut Source,
        start: Instant,
        emit: &mut Emit,
        deadline: Instant,
    ) -> Result<()> {
        // A pid in a TOC cannot establish the lifetime that was attached.
        // Keep the original but do not project it onto an unverified target.
        if !self.ready {
            return Ok(());
        }
        let toc = self.export(None, "toc.xml", deadline)?;
        let verified = self.trace_tables(&toc);
        source.publish(json!({"artifact":{"format":"instruments-toc","base64":STANDARD.encode(&toc),"raw_only":verified.is_err()}}),start.elapsed().as_nanos() as u64,emit);
        let names = verified?;
        let tables = names.iter().map(String::as_str).collect::<Vec<_>>();
        let bindings = json!({"tables":tables,"target":self.instance.id()});
        let mut publish = |expr: &str, file: &str, format: &str| {
            let data = match self.export(Some(expr), file, deadline) {
                Ok(data) => data,
                Err(e) => {
                    source.reject(format!("Instruments export {file} failed: {e}"));
                    return;
                }
            };
            source.publish(json!({"artifact":{"format":format,"base64":STANDARD.encode(data),"bindings":bindings}}),start.elapsed().as_nanos() as u64,emit);
        };
        let mut selected = std::collections::BTreeSet::new();
        if self.mode == "metal" {
            let schemas = [
                "gpu-counter-info",
                "gpu-counter-value",
                "metal-application-command-buffer-submissions",
                "metal-application-encoders-list",
                "metal-gpu-counter-intervals",
                "metal-gpu-counter-profile",
                "metal-resource-allocations",
                "metal-command-buffer-completed",
                "metal-application-intervals",
                "metal-object-label",
                "metal-command-buffer-to-accelerator-id",
                "metal-residency-set-interval",
            ];
            selected.extend(schemas);
            let predicate = schemas.map(|name| format!("@schema='{name}'")).join(" or ");
            publish(&format!("//table[{predicate}]"), "metal.xml", "metal-xml");
        } else {
            selected.insert("time-profile");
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
                    "CoreTypeByThread",
                    "CoreTypeByProcess",
                    "CountingModeSamples",
                ] {
                    if tables.contains(&table) {
                        selected.insert(table);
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
                        selected.insert(*schema);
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
        // Repeated schemas may have different settings. Address every selected
        // table by position. No user text is interpolated into XPath.
        let mut missing = Vec::new();
        let mut exported = 0;
        for name in &self.tables {
            if !tables.contains(&name.as_str()) {
                missing.push(name.as_str());
            } else if !selected.contains(name.as_str()) {
                for (i, _) in tables
                    .iter()
                    .enumerate()
                    .filter(|(_, schema)| **schema == name.as_str())
                {
                    exported += 1;
                    ensure!(exported <= 8, "too many matching Instruments tables");
                    publish(
                        &format!("//trace-toc/run/data/table[{}]", i + 1),
                        &format!("extra-{i}.xml"),
                        "instruments-xml",
                    );
                }
            }
        }
        ensure!(
            missing.is_empty(),
            "missing requested Instruments tables: {}",
            missing.join(", ")
        );
        Ok(())
    }
    pub fn close(
        mut self,
        sources: &mut [Source],
        start: Instant,
        emit: &mut Emit,
    ) -> Option<Value> {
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
        let mut report = json!({"status":"unconfirmed","directory":self.staging.dir.path(),"directory_identity":self.staging.identity});
        if !matches!(self.tool.0.try_wait(), Ok(Some(_))) {
            report["reason"] = json!("Instruments exit unconfirmed");
            return Some(report);
        }
        let archive = self.archive(source, start, emit, deadline, &mut report);
        if let Err(error) = &archive {
            source.reject(format!("Instruments bundle retention failed: {error}"));
        }
        if let Err(error) = self.save(source, start, emit, deadline) {
            source.reject(error);
        }
        let dir = match self.staging.directory() {
            Ok(dir) => dir,
            Err(error) => {
                report["reason"] = json!(error.to_string());
                return Some(report);
            }
        };
        match archive {
            Ok(()) => match std::fs::remove_dir_all(dir) {
                Ok(()) => return None,
                Err(error) => report["reason"] = json!(error.to_string()),
            },
            Err(error) => {
                report["status"] = json!("retained");
                report["reason"] = json!(error.to_string());
            }
        }
        match staged_bytes(dir) {
            Ok(size) => report["size"] = json!(size),
            Err(error) => report["size_error"] = json!(error.to_string()),
        }
        Some(report)
    }
}
