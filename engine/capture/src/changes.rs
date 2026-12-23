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
        matches!(source, "process" | "threads" | "hardware"),
        "source cannot join this execution. Select process, threads or hardware"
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
pub(crate) struct LiveSources<'a> {
    pub root: Option<&'a Instance>,
    pub sources: &'a mut Vec<Source>,
    pub counters: &'a mut Counters,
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
                if id == "hardware" {
                    *self.counters = self.counters.fresh()
                }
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
                let mut offer = provider(id).context("source unavailable")?.describe();
                offer["available"] = json!(true);
                offer["required"] = json!(!optional);
                offer["generation"] = json!(generation);
                let root = self.root.context("target binding lost")?;
                let mut counters = self.counters.fresh();
                match id {
                    "threads" => {
                        platforms::thread_rows(root)?;
                    }
                    "hardware" => {
                        #[cfg(target_os = "linux")]
                        {
                            offer["events"] = json!(counters.events.selected);
                        }
                        for row in counters.read(root)? {
                            ensure!(row["name"] != "counter_unavailable", "{}", row["reason"]);
                        }
                    }
                    _ => root.verify(&platforms::sample(root.pid)?.instance)?,
                }
                ensure!(
                    since.elapsed() < self.deadline,
                    "late source preparation expired"
                );
                offer["joined_ns"] = json!(self.start.elapsed().as_nanos() as u64);
                // All joinable providers read OS handles and create no files.
                self.sources.push(Source::start(&offer, Path::new(""))?);
                if id == "hardware" {
                    *self.counters = counters;
                }
                Ok(json!(generation))
            }
            _ => bail!("unsupported change"),
        }
    }
}
