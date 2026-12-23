// A late source joins the already bound process. Changes never alter the
// command or request a second launch.
use crate::{
    platforms::{self, Instance, counters::Counters},
    sources::provider,
    stream::{Emit, Source},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub fn live_change(source: &str) -> Result<()> {
    ensure!(
        provider(source).is_some_and(|source| source.live_change()),
        "source cannot join this execution. See live_change in discover"
    );
    Ok(())
}
pub(crate) fn refuse_before_release(command: &str, emit: &mut Emit) -> Result<()> {
    let cmd: Value = serde_json::from_str(command)?;
    emit(
        "@control",
        json!({"id":cmd["id"],"action":cmd["action"],"source":cmd["source"],"status":"refused","reason":"work not released","effective_ns":null}),
    )
}
#[derive(Default)]
pub(crate) struct Snapshots {
    pub counters: Counters,
    #[cfg(target_os = "macos")]
    pub unwind: Option<platforms::unwind::Unwind>,
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ))]
    pub unwind: platforms::unwind::Unwind,
    #[cfg(target_os = "linux")]
    images: platforms::images::Images,
    #[cfg(windows)]
    images: platforms::Images,
}
impl Snapshots {
    pub fn read(&mut self, id: &str, root: &Instance) -> Result<Vec<Value>> {
        match id {
            "threads" => platforms::thread_rows(root),
            "hardware" => self.counters.read(root),
            #[cfg(all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ))]
            "linux.unwind" => self.unwind.read(root),
            #[cfg(target_os = "macos")]
            "macos.unwind" => self
                .unwind
                .as_mut()
                .context("unarmed stack helper")?
                .read(root),
            #[cfg(target_os = "macos")]
            "macos.sockets" => platforms::sockets::rows(root),
            #[cfg(target_os = "macos")]
            "macos.nettop" => platforms::nettop::rows(root),
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            "macos.vm" | "linux.vm" | "windows.vm" => platforms::vm::rows(root),
            #[cfg(target_os = "linux")]
            "linux.images" => self.images.read(root),
            #[cfg(windows)]
            "windows.images" => self.images.read(root),
            #[cfg(windows)]
            "windows.sockets" => platforms::sockets::rows(root),
            #[cfg(target_os = "linux")]
            "linux.cgroup" => platforms::cgroup::rows(root),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            "linux.host" | "macos.host" => platforms::host::rows(root),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            "linux.disk" | "macos.disk" => platforms::disk::rows(root),
            #[cfg(target_os = "linux")]
            "linux.io" => platforms::io::rows(root),
            #[cfg(target_os = "linux")]
            "linux.sockets" => platforms::sockets::rows(root),
            _ => bail!("unknown snapshot source {id}"),
        }
    }
    fn reset(&mut self, id: &str) {
        if id == "hardware" {
            self.counters = self.counters.fresh()
        }
        #[cfg(any(target_os = "linux", windows))]
        if matches!(id, "linux.images" | "windows.images") {
            self.images = Default::default();
        }
    }
}

pub(crate) struct LiveSources<'a> {
    pub root: Option<&'a Instance>,
    pub sources: &'a mut Vec<Source>,
    pub snapshots: &'a mut Snapshots,
    pub start: Instant,
    pub deadline: Duration,
}
impl LiveSources<'_> {
    pub fn update(&mut self, command: &str, emit: &mut Emit) -> Result<()> {
        let cmd: Value = serde_json::from_str(command)?;
        let mut outcome = json!({"id":cmd["id"],"action":cmd["action"],"source":cmd["source"],"status":"refused"});
        match self.apply(&cmd) {
            Ok(generation) => {
                outcome["status"] = json!("applied");
                outcome["generation"] = generation;
                if cmd["action"] == "add_source"
                    && let Some(source) = cmd["source"].as_str().and_then(provider)
                {
                    outcome["monitoring"] = source.monitoring();
                    #[cfg(target_os = "linux")]
                    if source.id == "hardware" {
                        crate::sources::capabilities::selected_counters(
                            &mut outcome["monitoring"],
                            &self.snapshots.counters.events.selected,
                        );
                    }
                }
            }
            Err(e) => outcome["reason"] = json!(e.to_string()),
        }
        outcome["effective_ns"] = json!(self.start.elapsed().as_nanos() as u64);
        emit("@control", outcome)
    }

    fn apply(&mut self, cmd: &Value) -> Result<Value> {
        let since = Instant::now();
        let id = cmd["source"].as_str().context("missing source")?;
        live_change(id)?;
        let current = self.sources.iter().position(|s| s.enabled && s.id == id);
        match cmd["action"].as_str() {
            Some("remove_source") => {
                let index = current.context("source not active")?;
                self.snapshots.reset(id);
                Ok(self.sources[index].remove(self.start.elapsed().as_nanos() as u64))
            }
            Some("add_source") => {
                ensure!(current.is_none(), "source already active");
                let generation = cmd["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("missing change identity")?;
                let optional = cmd
                    .get("optional")
                    .map(|x| x.as_bool().context("invalid optional flag"))
                    .transpose()?
                    .unwrap_or(false);
                let provider = provider(id).context("source unavailable")?;
                if let Some(reason) = provider.host_blocker() {
                    bail!(reason)
                }
                let mut offer = provider.describe();
                offer["available"] = json!(true);
                offer["required"] = json!(!optional);
                offer["generation"] = json!(generation);
                let root = self.root.context("target binding lost")?;
                // Probe a new generation independently. Its first published
                // image snapshot must include everything visible at that point.
                let mut probe = Snapshots::default();
                if id == "process" {
                    root.verify(&platforms::sample(root.pid)?.instance)?;
                } else {
                    if id == "hardware" {
                        probe.counters = self.snapshots.counters.fresh();
                        #[cfg(target_os = "linux")]
                        {
                            offer["events"] = json!(probe.counters.events.selected);
                        }
                        #[cfg(any(target_os = "macos", windows))]
                        {
                            offer["events"] = platforms::counters::events();
                        }
                    }
                    for row in probe.read(id, root)? {
                        ensure!(row["name"] != "counter_unavailable", "{}", row["reason"]);
                    }
                }
                ensure!(
                    since.elapsed() < self.deadline,
                    "late source preparation expired"
                );
                offer["joined_ns"] = json!(self.start.elapsed().as_nanos() as u64);
                // All joinable providers read OS handles and create no files.
                self.sources.push(Source::start(&offer, Path::new(""))?);
                if id == "hardware" {
                    self.snapshots.counters = probe.counters;
                } else {
                    self.snapshots.reset(id);
                }
                Ok(json!(generation))
            }
            _ => bail!("unsupported change"),
        }
    }
}
