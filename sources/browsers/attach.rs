//! Profile only a caller-selected main world. No browser target enumeration,
//! script reads, Runtime.evaluate, auto-attachment or page controls.
use crate::{
    platforms::{self, Instance},
    stream::{Emit, Source},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};
use tungstenite::{Message, WebSocket, client::client_with_config, protocol::WebSocketConfig};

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

pub(crate) struct Attachment {
    ws: WebSocket<Socket>,
    index: usize,
    next: u32,
    main: Value,
    context: Option<i64>,
    scripts: HashMap<String, Value>,
    inputs: Value,
    parsed: HashSet<String>,
    events: usize,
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
        let result =
            Self::open(index, owner, &binding["selection"], deadline).and_then(|mut observer| {
                // After arming we poll without blocking, bounded by the session.
                observer.ws.get_mut().deadline = start + Duration::from_secs(32);
                observer.inputs = binding["scripts"].clone();
                let at = start.elapsed().as_nanos() as u64;
                let mut row = observer.main.clone();
                row["kind"] = json!("browser.attached");
                row["time_ns"] = json!(at);
                sources[index].try_publish(row, at, emit)?;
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
        selection: &Value,
        deadline: Instant,
    ) -> Result<Self> {
        let owner = owner.context("browser lifetime missing")?;
        let target = selection["target"].as_str().context("missing target")?;
        let port = selection["port"].as_u64().context("missing port")? as u16;
        let stream = platforms::loopback::connect(owner, port, deadline)?;
        let conn = Socket {
            stream,
            deadline,
            remaining: LIMIT,
        };
        let url = format!("ws://127.0.0.1:{port}/devtools/page/{target}");
        let config = WebSocketConfig::default()
            .max_message_size(Some(LIMIT))
            .max_frame_size(Some(LIMIT));
        let (ws, _) = client_with_config(url.as_str(), conn, Some(config))
            .map_err(|_| anyhow::anyhow!("DevTools page handshake refused"))?;
        let mut observer = Self {
            ws,
            index,
            next: 0,
            main: json!({"target":owner.id(),"page":target,"loader":selection["loader"],"runtime":"chromium","engine":"v8","scope":"main document default world"}),
            context: None,
            scripts: HashMap::new(),
            inputs: Value::Null,
            parsed: HashSet::new(),
            events: 0,
        };
        let info = observer.command("Target.getTargetInfo")?;
        let page = &info["targetInfo"];
        ensure!(
            page["type"] == "page" && page["targetId"] == target,
            "DevTools selected another target"
        );
        observer.main["browser_context"] = page["browserContextId"].clone();
        observer.command("Page.enable")?;
        observer.verify()?;
        observer.command("Runtime.enable")?;
        ensure!(observer.context.is_some(), "no unique main world");
        observer.command("Debugger.enable")?;
        observer.command("Profiler.enable")?;
        observer.command("Profiler.start")?;
        observer.ws.get_mut().stream.set_nonblocking(true)?;
        Ok(observer)
    }
    fn verify(&mut self) -> Result<()> {
        let tree = self.command("Page.getFrameTree")?;
        let frame = &tree["frameTree"]["frame"];
        ensure!(
            frame["id"] == self.main["page"]
                && frame["loaderId"] == self.main["loader"]
                && frame.get("parentId").is_none(),
            "selected Chromium document changed"
        );
        Ok(())
    }
    fn command(&mut self, method: &str) -> Result<Value> {
        self.next += 1;
        self.ws
            .send(Message::text(
                json!({"id":self.next,"method":method}).to_string(),
            ))
            .context("DevTools write failed")?;
        loop {
            if let Some(result) = self.receive()? {
                ensure!(
                    result["id"] == self.next && result.get("result").is_some(),
                    "DevTools rejected {method}"
                );
                return Ok(result["result"].clone());
            }
        }
    }
    fn receive(&mut self) -> Result<Option<Value>> {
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
        if obj.get("id").is_some() {
            return Ok(Some(obj));
        }
        let p = &obj["params"];
        match obj["method"].as_str().unwrap_or("") {
            "Inspector.detached"
            | "Inspector.targetCrashed"
            | "Runtime.executionContextsCleared"
            | "Debugger.paused" => bail!("selected document interrupted"),
            "Page.frameNavigated" if p["frame"].get("parentId").is_none() => {
                bail!("selected document navigated")
            }
            "Page.frameDetached" if p["frameId"] == self.main["page"] => {
                bail!("selected frame detached")
            }
            "Runtime.executionContextDestroyed"
                if p["executionContextId"].as_i64() == self.context =>
            {
                bail!("selected execution context ended")
            }
            "Runtime.executionContextCreated" => {
                let c = &p["context"];
                let aux = &c["auxData"];
                if aux["isDefault"] == true && aux["frameId"] == self.main["page"] {
                    ensure!(self.context.is_none(), "main world replaced");
                    self.context = Some(c["id"].as_i64().context("no context id")?);
                    let unique = c["uniqueId"]
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 128)
                        .context("no execution lifetime")?;
                    self.main["context"] = json!(unique);
                    self.main["frame"] = self.main["page"].clone();
                }
            }
            "Debugger.scriptParsed" => {
                let id = p["scriptId"].as_str().context("missing script identity")?;
                ensure!(
                    id.len() <= 32 && id != "0" && self.parsed.insert(id.to_owned()),
                    "ambiguous script identity"
                );
                if self.context.is_some() && p["executionContextId"].as_i64() == self.context {
                    let hash = p["hash"].as_str().context("missing script hash")?;
                    ensure!(hash.len() <= 128 && !hash.is_empty(), "invalid script hash");
                    self.scripts.insert(
                        id.to_owned(),
                        json!({
                            "scriptId":id,"executionContextId":self.context,"sha256":hash,
                            "startLine":p["startLine"],"startColumn":p["startColumn"],
                            "url":p["url"].as_str().filter(|s|s.len()<=4096),
                        "sourceMapURL":p["sourceMapURL"].as_str().filter(|s|!s.is_empty() && s.len()<=256)
                        }),
                    );
                }
            }
            _ => (),
        }
        Ok(None)
    }
    fn poll(&mut self) -> Result<()> {
        for _ in 0..64 {
            match self.receive() {
                Err(e)
                    if e.downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::WouldBlock) =>
                {
                    return Ok(());
                }
                Err(e) => return Err(e),
                Ok(Some(_)) => bail!("unexpected DevTools reply"),
                Ok(None) => (),
            }
        }
        Ok(())
    }
    pub(crate) fn disconnected(&mut self, sources: &mut [Source]) -> bool {
        if let Err(error) = self.poll() {
            sources[self.index].reject(error);
            return true;
        }
        false
    }
    pub(crate) fn close(mut self, sources: &mut [Source], start: Instant, emit: &mut Emit) {
        let source = &mut sources[self.index];
        let result = self
            .finish()
            .and_then(|row| source.try_publish(row, start.elapsed().as_nanos() as u64, emit));
        if let Err(error) = result {
            source.reject(error)
        }
    }
    fn finish(&mut self) -> Result<Value> {
        self.ws.get_mut().deadline = Instant::now() + Duration::from_secs(2);
        self.ws.get_mut().stream.set_nonblocking(false)?;
        let mut report = self.command("Profiler.stop")?;
        self.verify()?;
        let _ = self.ws.close(None);
        let profile = scoped_profile(&mut report["profile"], &self.scripts, &self.inputs)?;
        let bytes = serde_json::to_vec(&profile)?;
        ensure!(bytes.len() <= LIMIT, "selected profile exceeds byte limit");
        Ok(
            json!({"artifact":{"format":"cpuprofile","base64":STANDARD.encode(bytes),"bindings":self.main}}),
        )
    }
}

// A V8 isolate can include unrelated contexts. Keep only observed scripts
// belonging to the chosen main world. Drop samples of other leaves and their
// identity, rebuilding deltas between retained samples and trimming the tree.
fn scoped_profile(
    report: &mut Value,
    scripts: &HashMap<String, Value>,
    inputs: &Value,
) -> Result<Value> {
    let mut nodes = vec![];
    let mut bound = vec![];
    let mut linked = HashSet::new();
    let mut remaining = 4u64 << 20;
    let mut selected = HashSet::new();
    for node in report["nodes"]
        .as_array_mut()
        .context("missing profile nodes")?
    {
        let Some(script) = node["callFrame"]["scriptId"]
            .as_str()
            .and_then(|id| scripts.get(id))
        else {
            continue;
        };
        let id = node["id"].as_u64().context("invalid profile node")?;
        ensure!(selected.insert(id), "duplicate profile node");
        let mut frame = node["callFrame"].take();
        frame["script_hash"] = script["sha256"].clone();
        if bound.len() < 4096 && linked.insert(script["scriptId"].as_str().unwrap()) {
            bound.push(super::script::bind(script, inputs, &mut remaining));
        }
        nodes.push(json!({"id":id,"callFrame":frame,"children":node["children"].take()}));
    }
    for node in &mut nodes {
        let mut children = node["children"].take();
        if let Some(ids) = children.as_array_mut() {
            ids.retain(|id| id.as_u64().is_some_and(|v| selected.contains(&v)))
        }
        node["children"] = children;
    }
    let mut samples = vec![];
    let mut deltas = vec![];
    let mut elapsed = 0i64;
    let ids = report["samples"].as_array().context("missing samples")?;
    let timings = report["timeDeltas"].as_array().context("missing deltas")?;
    ensure!(ids.len() == timings.len(), "sample count mismatch");
    for (id, delta) in ids.iter().zip(timings) {
        elapsed = elapsed
            .checked_add(delta.as_i64().context("invalid delta")?)
            .context("sample time overflow")?;
        if selected.contains(&id.as_u64().context("invalid sample node")?) {
            samples.push(id);
            deltas.push(elapsed);
            elapsed = 0;
        }
    }
    ensure!(
        !samples.is_empty(),
        "no samples attributed to selected context"
    );
    Ok(
        json!({"nodes":nodes,"samples":samples,"timeDeltas":deltas,"startTime":report["startTime"],"endTime":report["endTime"],"scripts":bound}),
    )
}
