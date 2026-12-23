//! Only a caller-selected page. Worker discovery is opt-in, uses that page's
//! filtered session and never asks the browser for its global target list.
mod inventory;
pub use inventory::BrowserInspection;
mod world;
use crate::{
    platforms::{self, Instance},
    stream::{Emit, Source},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};
use tungstenite::{Message, WebSocket, client::client_with_config, protocol::WebSocketConfig};
use world::World;

const LIMIT: usize = 16 << 20;
struct Socket {
    stream: TcpStream,
    deadline: Instant,
    remaining: usize,
}
impl Socket {
    fn left(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|v| !v.is_zero())
            .ok_or(io::ErrorKind::TimedOut.into())
    }
}
impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.left()?))?;
        if self.remaining == 0 {
            return Err(io::Error::other("DevTools byte budget exceeded"));
        }
        let size = self.remaining.min(buf.len());
        let n = self.stream.read(&mut buf[..size])?;
        self.remaining -= n;
        Ok(n)
    }
}
impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.left()?))?;
        self.stream.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

struct Channel {
    ws: WebSocket<Socket>,
    events: usize,
    next: u32,
}
impl Channel {
    fn connect(
        owner: &Instance,
        port: u16,
        target: &str,
        deadline: Instant,
        limit: usize,
    ) -> Result<Self> {
        let stream = platforms::loopback::connect(owner, port, deadline)?;
        let conn = Socket {
            stream,
            deadline,
            remaining: limit,
        };
        let url = format!("ws://127.0.0.1:{port}/devtools/page/{target}");
        let config = WebSocketConfig::default()
            .max_message_size(Some(limit))
            .max_frame_size(Some(limit));
        let (ws, _) = client_with_config(url.as_str(), conn, Some(config))
            .map_err(|_| anyhow::anyhow!("DevTools page handshake refused"))?;
        Ok(Self {
            ws,
            events: 0,
            next: 0,
        })
    }
    fn send(&mut self, method: &str, params: Value, session: Option<String>) -> Result<u32> {
        self.next += 1;
        let mut request = json!({"id":self.next,"method":method,"params":params});
        if let Some(session) = session {
            request["sessionId"] = json!(session);
        }
        self.ws
            .send(Message::text(request.to_string()))
            .context("DevTools write failed")?;
        Ok(self.next)
    }

    fn read(&mut self) -> Result<Option<Value>> {
        let message = self.ws.read().map_err(|e| match e {
            tungstenite::Error::Io(error) => anyhow::Error::from(error),
            _ => anyhow::anyhow!("DevTools connection lost"),
        })?;
        self.events += 1;
        ensure!(self.events <= 32768, "DevTools event budget exceeded");
        let text = match message {
            Message::Text(text) => text,
            Message::Ping(_) | Message::Pong(_) => return Ok(None),
            _ => bail!("DevTools page disconnected"),
        };
        let obj: Value = serde_json::from_str(&text)?;
        Ok(Some(obj))
    }
}

fn worker_filter() -> Value {
    json!({"autoAttach":true,"waitForDebuggerOnStart":false,"flatten":true,
        "filter":[{"type":"worker"},{"exclude":true}]})
}

pub(crate) struct Attachment {
    channel: Channel,
    index: usize,
    start: Instant,
    page: Value,
    selection: Value,
    chain: Vec<(String, String)>,
    exclusive: HashSet<String>,
    shared: usize,
    worlds: Vec<World>,
    inputs: Value,
    omitted: usize,
    stopping: bool,
}

impl Attachment {
    pub(crate) fn arm(
        sources: &mut [Source],
        owner: Option<&Instance>,
        binding: &Value,
        start: Instant,
        deadline: Instant,
        emit: &mut Emit,
    ) -> Option<Self> {
        let index = sources
            .iter()
            .position(|s| s.enabled && s.id == "chromium.page")?;
        let result = Self::open(index, owner, binding, start, deadline).and_then(|mut observer| {
            observer.channel.ws.get_mut().deadline = start + Duration::from_secs(32);
            observer.announce(&mut sources[index], emit)?;
            Ok(observer)
        });
        match result {
            Ok(observer) => Some(observer),
            Err(e) => {
                sources[index].reject(e);
                None
            }
        }
    }

    fn open(
        index: usize,
        owner: Option<&Instance>,
        binding: &Value,
        start: Instant,
        deadline: Instant,
    ) -> Result<Self> {
        let owner = owner.context("browser lifetime missing")?;
        let selection = &binding["selection"];
        let target = selection["target"].as_str().context("missing target")?;
        let port = selection["port"].as_u64().context("missing port")? as u16;
        let mut observer = Self {
            channel: Channel::connect(owner, port, target, deadline, LIMIT)?,
            index,
            start,
            omitted: 0,
            stopping: false,
            page: json!({"target":owner.id(),"page":target,"page_loader":selection["loader"],
                "runtime":"chromium","engine":"v8"}),
            selection: selection.clone(),
            inputs: binding["scripts"].clone(),
            chain: vec![],
            exclusive: HashSet::new(),
            shared: 0,
            worlds: vec![],
        };
        let info = observer.command("Target.getTargetInfo", json!({}))?;
        let page = &info["targetInfo"];
        ensure!(
            page["type"] == "page" && page["targetId"] == target,
            "DevTools selected another target"
        );
        observer.page["browser_context"] = page["browserContextId"].clone();
        let version = observer.command("Browser.getVersion", json!({}))?;
        for key in ["product", "jsVersion", "protocolVersion"] {
            if let Some(value) = version[key].as_str().filter(|s| s.len() <= 128) {
                observer.page["version"][key] = json!(value);
            }
        }
        observer.command("Page.enable", json!({}))?;
        observer.verify()?;
        if selection.get("worker").is_none() {
            let mut frame = observer.page.clone();
            let (id, loader) = observer.chain.last().context("missing frame")?;
            frame["frame"] = json!(id);
            frame["loader"] = json!(loader);
            frame["scope"] = json!(if observer.chain.len() == 1 {
                "main document default world"
            } else {
                "nested frame default world"
            });
            if observer.chain.len() > 1 {
                frame["parent_frame"] = json!(observer.chain[observer.chain.len() - 2].0);
            }
            observer.add_world(None, frame)?;
        }
        if selection.get("worker").is_some() || selection["follow_workers"] == true {
            observer.command("Target.setAutoAttach", worker_filter())?;
        }
        ensure!(
            !observer.worlds.is_empty(),
            "selected worker unavailable on this page"
        );
        // The requested document (or exact worker) must be active before we
        // announce success. New workers can join asynchronously thereafter.
        while observer.worlds[0].pending.is_some() && observer.worlds[0].error.is_none() {
            ensure!(observer.receive()?.is_none(), "unexpected DevTools reply");
        }
        if let Some(reason) = &observer.worlds[0].error {
            bail!("{reason}");
        }
        observer.verify()?;
        observer.channel.ws.get_mut().stream.set_nonblocking(true)?;
        Ok(observer)
    }

    fn verify(&mut self) -> Result<()> {
        let frame = self.selection.get("worker").is_none();
        let method = if frame {
            "Page.getResourceTree"
        } else {
            "Page.getFrameTree"
        };
        let tree = self.command(method, json!({}))?;
        let root = &tree["frameTree"]["frame"];
        ensure!(
            root["id"] == self.page["page"]
                && root["loaderId"] == self.page["page_loader"]
                && root.get("parentId").is_none(),
            "selected Chromium document changed"
        );
        let selected = self.selection.get("frame").unwrap_or(&root["id"]);
        let mut chain = vec![];
        ensure!(
            path(&tree["frameTree"], selected, &mut chain)?,
            "selected frame unavailable in this page session"
        );
        if let Some(expected) = self.selection.get("frame_loader") {
            ensure!(
                chain.last().is_some_and(|(_, loader)| expected == loader),
                "selected frame document changed"
            );
        }
        ensure!(
            self.chain.is_empty() || self.chain == chain,
            "selected frame ancestry changed"
        );
        if frame {
            let (urls, shared) = resources(&tree["frameTree"], selected);
            self.shared = self.shared.max(shared);
            if self.chain.is_empty() {
                self.exclusive = urls;
            } else {
                self.exclusive.retain(|url| urls.contains(url));
            }
        }
        self.chain = chain;
        Ok(())
    }

    fn command(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.channel.send(method, params, None)?;
        loop {
            if let Some(mut reply) = self.receive()? {
                ensure!(
                    reply["id"] == id
                        && reply.get("sessionId").is_none()
                        && reply["result"].is_object(),
                    "DevTools rejected {method}"
                );
                return Ok(reply["result"].take());
            }
        }
    }

    fn add_world(&mut self, session: Option<String>, binding: Value) -> Result<()> {
        let i = self.worlds.len();
        self.worlds.push(World::new(session, binding));
        self.issue(i, "Runtime.enable")
    }

    fn issue(&mut self, i: usize, method: &'static str) -> Result<()> {
        let id = self
            .channel
            .send(method, json!({}), self.worlds[i].session.clone())?;
        self.worlds[i].pending = Some((id, method));
        Ok(())
    }

    fn worker(&mut self, p: &Value) -> Result<()> {
        let info = &p["targetInfo"];
        let selected = self.selection.get("worker");
        ensure!(
            selected.is_some() || self.selection["follow_workers"] == true,
            "unexpected automatic attachment"
        );
        if selected.is_some_and(|id| info["targetId"] != *id) {
            return Ok(());
        }
        let session = p["sessionId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .context("invalid worker session")?;
        ensure!(
            info["type"] == "worker"
                && info["browserContextId"] == self.page["browser_context"]
                && info["targetId"]
                    .as_str()
                    .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                && p["waitingForDebugger"] == false,
            "unexpected worker identity or debugger state"
        );
        ensure!(
            self.worlds
                .iter()
                .all(|w| w.session.as_deref() != Some(session)
                    && w.binding["worker"] != info["targetId"]),
            "worker target or session reused"
        );
        if self.stopping || self.worlds.len() >= 9 {
            self.omitted += 1;
            return Ok(());
        }
        let mut binding = self.page.clone();
        binding["worker"] = info["targetId"].clone();
        binding["scope"] = json!("page-associated dedicated worker, originating frame unknown");
        binding["discovered_ns"] = json!(self.start.elapsed().as_nanos() as u64);
        self.add_world(Some(session.to_owned()), binding)
    }

    fn receive(&mut self) -> Result<Option<Value>> {
        let Some(obj) = self.channel.read()? else {
            return Ok(None);
        };
        let session = obj
            .get("sessionId")
            .map(|s| s.as_str().context("invalid session id"))
            .transpose()?;
        if let Some(id) = obj.get("id") {
            let Some(i) = self
                .worlds
                .iter()
                .position(|w| w.pending.is_some_and(|(n, _)| *id == n))
            else {
                return Ok(Some(obj));
            };
            let world = &mut self.worlds[i];
            ensure!(
                world.session.as_deref() == session,
                "reply crossed DevTools sessions"
            );
            let (_, method) = world.pending.take().unwrap();
            if world.error.is_none() {
                match world.advance(method, obj, self.start.elapsed().as_nanos() as u64) {
                    Ok(Some(next)) if !self.stopping => self.issue(i, next)?,
                    Err(e) => world.error = Some(e.to_string()),
                    _ => {}
                }
            }
            return Ok(None);
        }
        let p = &obj["params"];
        let method = obj["method"].as_str().unwrap_or("");
        if session.is_none() {
            let in_path = |id: &Value| {
                *id == self.page["page"] || self.chain.iter().any(|(frame, _)| id == frame)
            };
            match method {
                "Page.frameNavigated"
                    if p["frame"].get("parentId").is_none() || in_path(&p["frame"]["id"]) =>
                {
                    bail!("selected document navigated")
                }
                "Page.frameDetached" if in_path(&p["frameId"]) => bail!("selected frame detached"),
                "Page.frameNavigated" | "Page.frameDetached"
                    if self.selection.get("worker").is_none() && !self.chain.is_empty() =>
                {
                    bail!("document resource ownership changed during capture")
                }
                "Inspector.detached" | "Inspector.targetCrashed" => {
                    bail!("selected page disconnected")
                }
                "Target.attachedToTarget" => self.worker(p)?,
                "Target.detachedFromTarget" => {
                    if let Some(world) = self
                        .worlds
                        .iter_mut()
                        .find(|w| w.session.as_ref().is_some_and(|s| p["sessionId"] == *s))
                    {
                        world.error = Some("selected worker detached".into());
                    }
                }
                _ => {}
            }
        }
        if let Some(world) = self
            .worlds
            .iter_mut()
            .find(|w| w.session.as_deref() == session)
            && world.error.is_none()
            && let Err(error) = world.event(method, p)
        {
            world.error = Some(error.to_string());
        }
        Ok(None)
    }

    fn announce(&mut self, source: &mut Source, emit: &mut Emit) -> Result<()> {
        for world in &mut self.worlds {
            if !world.announced
                && world.error.is_none()
                && let Some(at) = world.binding["started_ns"].as_u64()
            {
                let mut row = world.binding.clone();
                row["kind"] = json!("browser.attached");
                row["time_ns"] = json!(at);
                source.try_publish(row, at, emit)?;
                world.announced = true;
            }
        }
        Ok(())
    }

    fn poll(&mut self) -> Result<()> {
        for _ in 0..64 {
            match self.receive() {
                Err(e)
                    if e.downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::WouldBlock) =>
                {
                    break;
                }
                Err(e) => return Err(e),
                Ok(Some(_)) => bail!("unexpected DevTools reply"),
                Ok(None) => (),
            }
        }
        if let Some(reason) = &self.worlds[0].error {
            bail!("{reason}");
        }
        Ok(())
    }

    pub(crate) fn disconnected(&mut self, sources: &mut [Source], emit: &mut Emit) -> bool {
        let source = &mut sources[self.index];
        if let Err(error) = self.poll().and_then(|()| self.announce(source, emit)) {
            source.reject(error);
            return true;
        }
        false
    }

    pub(crate) fn close(mut self, sources: &mut [Source], start: Instant, emit: &mut Emit) {
        let source = &mut sources[self.index];
        if let Err(error) = self.finish().and_then(|()| self.announce(source, emit)) {
            source.reject(error);
            return;
        }
        let mut remaining = 4u64 << 20;
        for world in &mut self.worlds {
            if world.session.is_none() {
                world.restrict(&self.exclusive, self.shared);
            }
            let result = match world.error.take() {
                Some(reason) => Err(anyhow::anyhow!(reason)),
                None => world.artifact(&self.inputs, &mut remaining),
            };
            let at = start.elapsed().as_nanos() as u64;
            match result {
                Ok(row) => source.publish(row, at, emit),
                Err(error) => {
                    let mut row = world.binding.clone();
                    row["kind"] = json!("browser.context_gap");
                    row["reason"] = json!(error.to_string());
                    row["time_ns"] = json!(at);
                    source.publish(row, at, emit);
                    source.reject(error);
                }
            }
        }
        if self.omitted > 0 {
            let at = start.elapsed().as_nanos() as u64;
            source.publish(
                json!({"kind":"browser.worker_gap","omitted":self.omitted,"time_ns":at,
                "reason":"worker limit reached or recording ended before attachment"}),
                at,
                emit,
            );
            source.reject("worker coverage incomplete");
        }
    }

    fn finish(&mut self) -> Result<()> {
        self.stopping = true;
        self.channel.ws.get_mut().deadline = Instant::now() + Duration::from_secs(2);
        self.channel.ws.get_mut().stream.set_nonblocking(false)?;
        // Stop concurrently. A busy worker must not extend another world's
        // requested sampling window while its response is being delivered.
        for i in 0..self.worlds.len() {
            let world = &mut self.worlds[i];
            if world.error.is_none() {
                if world.pending.is_none() && world.binding["started_ns"].is_u64() {
                    world.binding["stop_requested_ns"] =
                        json!(self.start.elapsed().as_nanos() as u64);
                    self.issue(i, "Profiler.stop")?;
                } else {
                    world.error = Some("worker setup incomplete at stop".into());
                }
            }
        }
        while self
            .worlds
            .iter()
            .any(|w| w.error.is_none() && w.pending.is_some())
        {
            ensure!(self.receive()?.is_none(), "unexpected DevTools reply");
        }
        self.verify()?;
        let _ = self.channel.ws.close(None);
        Ok(())
    }
}

// Record only the lineage of the selected frame. Recheck every ancestor
// loader after capture so replacement cannot silently rebind the selection.
fn path(tree: &Value, selected: &Value, chain: &mut Vec<(String, String)>) -> Result<bool> {
    let frame = &tree["frame"];
    if let Some((id, _)) = chain.last() {
        ensure!(frame["parentId"] == *id, "frame parent changed");
    }
    let token = |key: &str| {
        frame[key]
            .as_str()
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .context("invalid document lineage")
    };
    chain.push((token("id")?.to_owned(), token("loaderId")?.to_owned()));
    if frame["id"] == *selected {
        return Ok(true);
    }
    for child in tree["childFrames"].as_array().into_iter().flatten() {
        if path(child, selected, chain)? {
            return Ok(true);
        }
    }
    chain.pop();
    Ok(false)
}

// V8 can reuse one compiled script and report only one scriptParsed context
// when several frames load the same URL. An ID alone cannot split its samples.
fn resources(tree: &Value, selected: &Value) -> (HashSet<String>, usize) {
    let mut pending = vec![tree];
    let mut owned = HashSet::new();
    let mut other = HashSet::new();
    while let Some(node) = pending.pop() {
        let urls = if node["frame"]["id"] == *selected {
            &mut owned
        } else {
            &mut other
        };
        let scripts = node["resources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["type"] == "Script")
            .map(|r| &r["url"]);
        for url in std::iter::once(&node["frame"]["url"]).chain(scripts) {
            if let Some(url) = url.as_str().filter(|s| !s.is_empty() && s.len() <= 4096) {
                urls.insert(url);
            }
        }
        pending.extend(node["childFrames"].as_array().into_iter().flatten());
    }
    let shared = owned.intersection(&other).count();
    (
        owned.difference(&other).map(|s| (*s).to_owned()).collect(),
        shared,
    )
}
