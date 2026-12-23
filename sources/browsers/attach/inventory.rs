//! An explicitly requested metadata snapshot of one page. A separate session
//! never enables the debugger, runtime or profiler, even on a selected worker.
use super::{Channel, worker_filter};
use crate::{
    platforms::{self, Instance},
    sources::{admission::executable_matches, browsers::devtools_id},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub struct BrowserInspection {
    owner: Instance,
    port: u16,
    target: String,
    loader: Option<String>,
    workers: bool,
}

impl BrowserInspection {
    // Validate before accepting a request. Do not touch the endpoint until the
    // caller has durably reserved its request key.
    pub fn prepare(input: &Value) -> Result<Self> {
        let pid = input["pid"]
            .as_u64()
            .filter(|p| (1..=i32::MAX as u64).contains(p))
            .context("expected a browser PID")? as u32;
        let port = input["port"]
            .as_u64()
            .filter(|p| (1..=65535).contains(p))
            .context("expected an existing loopback port")? as u16;
        let target = devtools_id(&input["page"])
            .context("expected a DevTools page id")?
            .to_owned();
        let loader = input
            .get("loader")
            .map(|v| {
                devtools_id(v)
                    .context("expected a document loader id")
                    .map(str::to_owned)
            })
            .transpose()?;
        let workers = input
            .get("workers")
            .map(|v| v.as_bool().context("workers must be boolean"))
            .transpose()?
            .unwrap_or(false);
        let owner = platforms::sample(pid)?.instance;
        ensure!(
            input["lifetime"] == owner.lifetime,
            "selected Chromium process lifetime changed"
        );
        ensure!(
            executable_matches("chromium.page", &owner.image),
            "select a Chromium browser process"
        );
        Ok(Self {
            owner,
            port,
            target,
            loader,
            workers,
        })
    }

    pub fn run(self) -> Result<Value> {
        let started = Instant::now();
        let mut channel = Channel::connect(
            &self.owner,
            self.port,
            &self.target,
            started + Duration::from_secs(2),
            2 << 20,
        )?;
        let mut workers = Workers::default();
        let info = workers.command(&mut channel, "Target.getTargetInfo", json!({}))?;
        let page = &info["targetInfo"];
        ensure!(
            page["type"] == "page" && page["targetId"] == self.target,
            "DevTools selected another target"
        );
        let browser_context = page
            .get("browserContextId")
            .map(|v| devtools_id(v).context("unexpected browser context id"))
            .transpose()?;
        let metadata = workers.command(&mut channel, "Browser.getVersion", json!({}))?;
        let mut version = json!({});
        for key in ["product", "jsVersion", "protocolVersion"] {
            if let Some(value) = metadata[key].as_str().filter(|s| s.len() <= 128) {
                version[key] = json!(value);
            }
        }
        let mut tree = workers.command(&mut channel, "Page.getFrameTree", json!({}))?;
        let root = &tree["frameTree"]["frame"];
        let loader = devtools_id(&root["loaderId"])
            .context("no current document loader")?
            .to_owned();
        ensure!(
            root["id"] == self.target
                && root.get("parentId").is_none()
                && self.loader.as_ref().is_none_or(|id| *id == loader),
            "selected Chromium document changed"
        );
        if self.workers {
            workers.context = Some(page["browserContextId"].clone());
            workers.command(&mut channel, "Target.setAutoAttach", worker_filter())?;
            tree = workers.command(&mut channel, "Page.getFrameTree", json!({}))?;
            let after = &tree["frameTree"]["frame"];
            ensure!(
                after["id"] == self.target
                    && after["loaderId"] == loader
                    && after.get("parentId").is_none(),
                "selected Chromium document changed"
            );
        }
        let _ = channel.ws.close(None);
        self.owner
            .verify(&platforms::sample(self.owner.pid)?.instance)?;
        let base = json!({"port":self.port,"target":self.target,"loader":loader,"lifetime":self.owner.lifetime});
        let mut contexts = vec![json!({"kind":"page","selection":base})];
        let omitted_frames = frames(&tree["frameTree"], &base, &mut contexts)?;
        let omitted_workers = workers.active.len().saturating_sub(16);
        for id in workers.active.values().take(16) {
            let mut selection = base.clone();
            selection["worker"] = json!(id);
            contexts.push(json!({"kind":"worker","selection":selection}));
        }
        Ok(json!({
            "pid":self.owner.pid, "lifetime":self.owner.lifetime,"browser_context":browser_context,
            "version":version,"duration_ns":started.elapsed().as_nanos() as u64,
            "workers_requested":self.workers, "workers_detached":workers.detached,
            "omitted_frames":omitted_frames,"omitted_workers":omitted_workers,"contexts":contexts,
            "scope":"Snapshot of one page session. Separate frame targets and short-lived workers may be absent. Worker origin frames are unknown. Preview rechecks the process lifetime. Recording rechecks the selected document and worker."
        }))
    }
}

fn frames(tree: &Value, base: &Value, contexts: &mut Vec<Value>) -> Result<usize> {
    let Some(children) = tree.get("childFrames") else {
        return Ok(0);
    };
    let mut omitted = 0;
    for child in children.as_array().context("invalid frame tree")? {
        let f = &child["frame"];
        ensure!(
            f["parentId"] == tree["frame"]["id"]
                && f["id"] != base["target"]
                && devtools_id(&f["id"]).is_some(),
            "invalid frame ancestry"
        );
        if contexts.len() < 48 && devtools_id(&f["loaderId"]).is_some() {
            let mut selection = base.clone();
            selection["frame"] = f["id"].clone();
            selection["frame_loader"] = f["loaderId"].clone();
            contexts
                .push(json!({"kind":"frame","parent_frame":f["parentId"],"selection":selection}));
        } else {
            omitted += 1;
        }
        omitted += frames(child, base, contexts)?;
    }
    Ok(omitted)
}

#[derive(Default)]
struct Workers {
    context: Option<Value>,
    active: BTreeMap<String, String>,
    detached: usize,
}
impl Workers {
    fn command(&mut self, channel: &mut Channel, method: &str, params: Value) -> Result<Value> {
        let id = channel.send(method, params, None)?;
        loop {
            let Some(mut msg) = channel.read()? else {
                continue;
            };
            if msg.get("sessionId").is_some() {
                continue;
            }
            if msg.get("id").is_some() {
                ensure!(
                    msg["id"] == id && msg["result"].is_object(),
                    "Chromium refused {method}"
                );
                return Ok(msg["result"].take());
            }
            let p = &msg["params"];
            match msg["method"].as_str() {
                Some("Target.attachedToTarget") => {
                    let info = &p["targetInfo"];
                    let session = p["sessionId"]
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 128)
                        .context("invalid worker session")?;
                    ensure!(
                        self.context.as_ref() == Some(&info["browserContextId"])
                            && info["type"] == "worker"
                            && p["waitingForDebugger"] == false,
                        "unexpected worker identity or debugger state"
                    );
                    let worker = devtools_id(&info["targetId"]).context("invalid worker id")?;
                    ensure!(
                        self.active
                            .insert(session.to_owned(), worker.to_owned())
                            .is_none(),
                        "worker session reused"
                    );
                }
                Some("Target.detachedFromTarget") => {
                    let session = p["sessionId"].as_str().context("missing worker session")?;
                    ensure!(
                        self.active.remove(session).is_some(),
                        "unknown worker session"
                    );
                    self.detached += 1;
                }
                Some("Inspector.detached" | "Inspector.targetCrashed") => {
                    bail!("Chromium page unavailable")
                }
                _ => {}
            }
        }
    }
}
