//! a wait observes an existing receipt. only explicit controls change the worker.
use super::{Context, Output, Result, input};
use clap::Subcommand;
use serde_json::{Value, json};
use std::{
    fmt::Write,
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Subcommand)]
pub(crate) enum Requests {
    /// show a committed request receipt without waiting
    Status { request: String },
    /// wait for an existing request (ctrl-c leaves the worker running)
    Wait {
        request: String,
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u32>,
    },
    /// cancel a launch or a background profile query managed by hunin
    Cancel { request: String },
    /// finish observing a process without terminating it
    Detach { request: String },
    /// check owner liveness and recover a launch or control without repeating it
    Recover { request: String },
    /// coordinate existing work and independent producers
    #[command(subcommand)]
    Request(Action),
}
#[derive(Subcommand)]
pub(crate) enum Action {
    /// allocate a writable run for independent publications
    CreateRun {
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        investigation: Option<String>,
        #[arg(long)]
        conditions: Option<PathBuf>,
    },
    /// import the sealed profile of an interrupted source without executing the workload
    Replay {
        run: String,
        #[arg(long)]
        source: String,
    },
    /// release a prepared launch
    Release { request: String },
    /// request another resource snapshot
    Sample { request: String },
    /// finish a manually controlled capture
    Finish { request: String },
    /// stop admitting new trials in an ordered measurement
    Stop { request: String },
    /// resume at the next unstarted trial
    Continue { request: String },
    /// supply independent evidence for an uncertain launch or control
    Reconcile {
        request: String,
        #[arg(long)]
        generation: i64,
        #[arg(long)]
        view: u64,
        #[arg(long)]
        evidence: PathBuf,
        #[arg(long,action=clap::ArgAction::Set)]
        cleanup_complete: bool,
    },
}
impl Requests {
    pub fn run(self, cx: &Context) -> Result<Output> {
        let (action, request, details) = match self {
            Self::Status { request } => return cx.receipt(cx.lookup(&request)?),
            Self::Wait { request, timeout } => {
                return cx.report(
                    cx.lookup(&request)?,
                    true,
                    timeout.map(|n| Duration::from_secs(n.into())),
                );
            }
            Self::Detach { request } => ("detach", request, json!({})),
            Self::Cancel { request } => ("cancel", request, json!({})),
            Self::Recover { request } => ("recover", request, json!({})),
            Self::Request(a) => {
                match a {
                    Action::CreateRun {
                        label,
                        investigation,
                        conditions,
                    } => {
                        let mut d = json!({});
                        if let Some(label) = label {
                            d["label"] = json!(label);
                        }
                        if let Some(i) = investigation {
                            d["investigation"] = cx.reference("investigation", &i)?["id"].clone();
                        }
                        if let Some(path) = conditions {
                            d["conditions"] = input(&path)?;
                        }
                        return cx.finish(
                            cx.call("control", json!({"action":"create_run","details":d}))?,
                            true,
                        );
                    }
                    Action::Replay { run, source } => {
                        let r = cx.reference("run", &run)?;
                        return cx.finish(cx.call("control",json!({"action":"replay","run":r["id"],"details":{"source":source}}))?,true);
                    }
                    Action::Release { request } => ("release", request, json!({})),
                    Action::Sample { request } => ("sample", request, json!({})),
                    Action::Finish { request } => ("finish", request, json!({})),
                    Action::Stop { request } => ("stop_admission", request, json!({})),
                    Action::Continue { request } => ("continue", request, json!({})),
                    Action::Reconcile {
                        request,
                        generation,
                        view,
                        evidence,
                        cleanup_complete,
                    } => (
                        "reconcile",
                        request,
                        json!({"generation":generation,"view":view,"evidence":input(&evidence)?,"cleanup_complete":cleanup_complete}),
                    ),
                }
            }
        };
        let id = cx.server.request_id(cx.selection()?, &request)?;
        let args = if matches!(action, "stop_admission" | "continue") {
            json!({"action":action,"coordination":id})
        } else {
            let prior = cx.lookup(&id)?;
            let run = prior["receipt"]["run"]
                .as_str()
                .ok_or("run not assigned yet, check status before controlling this request")?;
            json!({"action":action,"launch":id,"run":run,"details":details})
        };
        let reply = cx.call("control", args)?;
        if action == "recover" {
            return cx.receipt(reply);
        }
        cx.finish(reply, true)
    }
}

impl Context {
    fn lookup(&self, request: &str) -> Result<Value> {
        let id = self.server.request_id(self.selection()?, request)?;
        self.call("open", json!({"lookup":{"request_id":id}}))
    }
    // status and recovery report an existing outcome. only a submission
    // or an explicit wait uses the workload's outcome as the exit status.
    fn receipt(&self, reply: Value) -> Result<Output> {
        let mut output = self.report(reply, false, None)?;
        if output.value["status"] == "terminal" {
            output.code = 0;
        }
        Ok(output)
    }
    pub fn finish(&self, reply: Value, detach: bool) -> Result<Output> {
        self.report(reply, !detach, None)
    }
    fn report(&self, mut reply: Value, wait: bool, timeout: Option<Duration>) -> Result<Output> {
        let started = Instant::now();
        let mut timed_out = false;
        while wait
            && matches!(reply["status"].as_str(), Some("accepted" | "pending"))
            && !matches!(
                reply["phase"].as_str(),
                Some("stopped" | "unstarted" | "ready")
            )
        {
            let ms = timeout
                .map(|d| d.saturating_sub(started.elapsed()).as_millis().min(500) as u64)
                .unwrap_or(500);
            if ms == 0 {
                timed_out = true;
                break;
            }
            let key = reply["receipt"]["request_id"]
                .as_str()
                .ok_or("missing request id")?;
            reply = self.call("open", json!({"lookup":{"request_id":key},"wait_ms":ms}))?;
        }
        if reply["receipt"]["coordination"].is_string()
            && reply["receipt"]["coordination"] == reply["receipt"]["request_id"]
        {
            reply = self.call(
                "open",
                json!({"lookup":{"coordination":reply["receipt"]["coordination"]}}),
            )?;
        }
        let text = if self.json {
            String::new()
        } else {
            self.summary(&reply)
        };
        let code = if timed_out {
            124
        } else if matches!(reply["status"].as_str(), Some("uncertain" | "error"))
            || reply["phase"] == "stopped"
            || reply["status"] == "terminal"
                && (!hunin_app::sidecar::trial_succeeded(&reply)
                    || reply["data"]["application_success"] == false)
        {
            1
        } else {
            0
        };
        Ok(Output {
            value: reply,
            text,
            code,
        })
    }
    fn summary(&self, v: &Value) -> String {
        let r = &v["receipt"];
        let d = if r["action"] == "recover" {
            &v["data"]["request"]["data"]
        } else {
            &v["data"]
        };
        let phase = v["phase"]
            .as_str()
            .or_else(|| v["status"].as_str())
            .unwrap_or("unknown");
        let mut text = format!(
            "{} · {}",
            v["project"]["project"].as_str().unwrap_or("hunin"),
            phase
        );
        if let Some(id) = r["request_id"].as_str() {
            let _ = write!(text, "\nrequest {id}");
        }
        if r["kind"] == "profile" {
            if let Some(n) = v["progress"]["scanned"].as_u64() {
                let _ = write!(text, "\nscanned {n} records");
            }
            if d["sources"].is_array() {
                let _ = write!(text, "\n{}", crate::reads::format_profiles(v));
            }
        }
        for (key, label) in [
            ("application_success", "application"),
            ("collection_complete", "collection"),
            ("cleanup_pending", "cleanup pending"),
        ] {
            if let Some(b) = d[key].as_bool() {
                let value = match (key, b) {
                    ("application_success", true) => "succeeded",
                    ("application_success", false) => "failed",
                    ("collection_complete", true) => "complete",
                    ("collection_complete", false) => "incomplete",
                    (_, true) => "yes",
                    _ => "no",
                };
                let _ = write!(text, "\n{label:<18}{value}");
            }
        }
        for (key, label) in [("elapsed_ns", "capture elapsed"), ("cpu_ns", "process cpu")] {
            if let Some(n) = d[key].as_u64().or_else(|| d[key].as_str()?.parse().ok()) {
                let _ = write!(text, "\n{label:<18}{:.3} ms", n as f64 / 1e6);
                if key == "elapsed_ns"
                    && let Some(scope) = d["elapsed_scope"].as_str()
                {
                    let _ = write!(text, " ({scope})");
                }
            }
        }
        if let Some(t) = d["trials"].as_array() {
            for trial in t {
                let _ = write!(
                    text,
                    "\n  {}  {}  {}",
                    trial["request_id"].as_str().unwrap_or("-"),
                    trial["phase"].as_str().unwrap_or("-"),
                    trial["run"].as_str().unwrap_or("-")
                );
            }
        }
        if let Some(kind) = d["error"]["kind"].as_str() {
            let _ = write!(text, "\nreason            {kind}");
        }
        if let Some(err) = v["error"]["message"].as_str() {
            let _ = write!(text, "\n{err}");
        }
        for x in d["warnings"].as_array().into_iter().flatten() {
            let _ = write!(text, "\nwarning  {x}");
        }
        if let Some(run) = r["run"].as_str() {
            if v["status"] == "terminal"
                && let Ok(project) = self.project()
            {
                if d["ownership"] == "borrowed" {
                    let summary = crate::measure::observed_summary(&project, run)
                        .unwrap_or_else(|e| format!("resource summary unavailable: {e}"));
                    let _ = write!(text, "\n{summary}");
                } else if let Some(view) = v["view"].as_u64()
                    && let Ok(profiles) = hunin_app::read::profiles::profiles(
                        &project,
                        &project.reference(run),
                        view,
                        None,
                        false,
                        5,
                    )
                    && profiles["data"]["sources"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty())
                {
                    let _ = write!(text, "\n\n{}", crate::reads::format_profiles(&profiles));
                }
            }
            let _ = write!(text, "\nrun {run}\n  hunin inspect {run}");
        }
        if let Some(id) = r["request_id"].as_str()
            && matches!(
                v["status"].as_str(),
                Some("accepted" | "pending" | "uncertain")
            )
        {
            let _ = write!(text, "\n  hunin status {id}");
            for action in d["controls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["arguments"]["action"].as_str())
            {
                let cmd = if matches!(action, "cancel" | "detach") {
                    ""
                } else {
                    "request "
                };
                let _ = write!(text, "\n  hunin {cmd}{action} {id}");
            }
        }
        text
    }
}
