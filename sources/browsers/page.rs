// Serve only approved bytes for this single launch. No filesystem routing,
// proxying, project access or executable requests on this listener.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

// A per-read timeout alone lets a trickle of bytes hold the recording open.
// Use the same absolute deadline across every read and response write.
struct Request {
    socket: TcpStream,
    deadline: Instant,
}
impl Request {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
    }
}
impl Read for Request {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(self.remaining()?))?;
        self.socket.read(bytes)
    }
}
impl Write for Request {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(Some(self.remaining()?))?;
        self.socket.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

pub(crate) struct Page {
    socket: TcpListener,
    prefix: String,
    html: Vec<u8>,
    scripts: Vec<Script>,
    frame: Option<Vec<u8>>,
    prepared: bool,
    calls: Option<File>,
    writer: Option<File>,
    safari: bool,
}
struct Script {
    route: &'static str,
    bytes: Vec<u8>,
    binding: Value,
    transformed: Option<std::path::PathBuf>,
    functions: Vec<Value>,
}
impl Script {
    fn serve(&mut self) -> Result<&[u8]> {
        if let Some(path) = self.transformed.as_ref() {
            let (metadata, truncated) =
                crate::stream::original(&path.with_extension("json"), 4 << 20)?;
            ensure!(!truncated, "instrumentation metadata exceeds limit");
            let mut manifest: Value = serde_json::from_slice(&metadata)?;
            let (script, truncated) = crate::stream::original(path, 8 << 20)?;
            ensure!(
                !truncated
                    && manifest["input"] == self.binding["sha256"]
                    && manifest["output"] == format!("{:x}", Sha256::digest(&script)),
                "wrong instrumentation build"
            );
            let output = manifest["output"].clone();
            let functions = manifest["functions"]
                .as_array_mut()
                .context("missing function table")?;
            for frame in functions.iter_mut() {
                frame["url"] = self.binding["url"].clone();
                frame["file"] = self.binding["javascript_file"].clone();
                frame["generation"] = output.clone();
            }
            let mut status = json!({});
            if let Err(error) = hunin_cpuprofile::bind_script(
                &self.binding,
                &mut functions.iter_mut().collect::<Vec<_>>(),
                &mut status,
                16 << 20,
            ) {
                for frame in functions.iter_mut() {
                    frame["mapping_error"] = json!(error.to_string());
                }
            }
            self.functions = std::mem::take(functions);
            self.bytes = script;
            self.transformed = None;
        }
        Ok(&self.bytes)
    }
}
fn token() -> Result<String> {
    let mut bytes = [0u8; 32];
    #[cfg(unix)]
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::Cryptography::{
            BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
        };
        ensure!(
            unsafe {
                BCryptGenRandom(
                    std::ptr::null_mut(),
                    bytes.as_mut_ptr(),
                    32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            } == 0,
            "system random source unavailable"
        );
    }
    Ok(bytes.iter().map(|v| format!("{v:02x}")).collect())
}
fn input(binding: &Value) -> Result<Vec<u8>> {
    let path = Path::new(binding["path"].as_str().context("missing browser input")?);
    let (data, truncated) = crate::stream::original(path, 4 << 20)?;
    ensure!(
        !truncated && format!("{:x}", Sha256::digest(&data)) == binding["sha256"],
        "browser input changed"
    );
    Ok(data)
}
impl Page {
    pub fn bind(binding: &Value, dir: &Path) -> Result<Option<Self>> {
        let Some(page) = binding.get("browser_page") else {
            return Ok(None);
        };
        let socket = TcpListener::bind(("127.0.0.1", 0))?;
        socket.set_nonblocking(true)?;
        let prefix = format!("/{}/", token()?);
        let instrument = binding.get("browser_instrument");
        if let Some(parser) = instrument {
            fs::write(dir.join("acorn.cjs"), input(parser)?)?;
            fs::write(dir.join("instrument.cjs"), include_bytes!("instrument.cjs"))?;
        }
        let mut scripts = vec![];
        let mut map_budget = 4 << 20;
        for (key, route) in [
            ("browser_script", "probe.js"),
            ("browser_worker", "worker.js"),
        ] {
            let Some(script) = binding.get(key) else {
                continue;
            };
            let bytes = input(script)?;
            let transformed = if instrument.is_some() {
                fs::write(dir.join(route), &bytes)?;
                Some(dir.join(format!("observed-{route}")))
            } else {
                None
            };
            let url = format!("http://{}{prefix}{route}", socket.local_addr()?);
            let mut metadata = json!({"url":url, "source":std::str::from_utf8(&bytes)?,
                "sha256":script["sha256"],"javascript_file":script["path"]});
            if binding["prepared_page"] == true {
                super::script::prepared(&mut metadata, &binding["browser_maps"], &mut map_budget);
            }
            scripts.push(Script {
                route,
                bytes,
                binding: metadata,
                transformed,
                functions: vec![],
            });
        }
        if let Some(mark) = binding["browser_wait"]["mark"].as_str() {
            fs::write(dir.join("wait-mark"), mark)?;
        }
        if binding["safari"]["process"] == true {
            fs::write(dir.join("identify-browser"), [])?;
        }
        Ok(Some(Self {
            socket,
            prefix,
            html: input(page)?,
            frame: binding.get("browser_frame").map(input).transpose()?,
            prepared: binding["prepared_page"] == true,
            scripts,
            calls: instrument
                .map(|_| {
                    fs::OpenOptions::new()
                        .append(true)
                        .open(dir.join("safari.jsonl"))
                })
                .transpose()?,
            writer: (binding["page_sdk"] == true)
                .then(|| {
                    fs::OpenOptions::new()
                        .append(true)
                        .open(dir.join("sdk.jsonl"))
                })
                .transpose()?,
            safari: binding.get("safari").is_some(),
        }))
    }
    pub fn scripts(&self) -> Option<Value> {
        (!self.safari && !self.scripts.is_empty())
            .then(|| Value::Array(self.scripts.iter().map(|s| s.binding.clone()).collect()))
    }
    pub fn url(&self) -> Result<String> {
        Ok(format!(
            "http://{}{}index.html",
            self.socket.local_addr()?,
            self.prefix
        ))
    }
    fn handle(&mut self, stream: TcpStream, pid: u32) -> Result<()> {
        stream.set_nonblocking(false)?;
        let mut stream = Request {
            socket: stream,
            deadline: Instant::now() + Duration::from_millis(300),
        };
        let mut reader = BufReader::new((&mut stream).take(81920));
        let mut request = String::new();
        reader.by_ref().take(2048).read_line(&mut request)?;
        ensure!(
            request.ends_with("\r\n"),
            "invalid or oversized request line"
        );
        let mut words = request.split_ascii_whitespace();
        let method = words.next().context("missing method")?;
        let route = words
            .next()
            .and_then(|s| s.strip_prefix(&self.prefix))
            .context("unknown channel")?;
        ensure!(
            words.next() == Some("HTTP/1.1") && words.next().is_none(),
            "invalid request line"
        );
        let mut length = None;
        let mut host = None;
        let mut origin = None;
        let mut content_type = None;
        loop {
            let mut line = String::new();
            ensure!(
                reader.read_line(&mut line)? > 0 && line.ends_with("\r\n"),
                "incomplete header"
            );
            if line == "\r\n" {
                break;
            }
            let (k, v) = line.split_once(':').context("header")?;
            ensure!(
                !k.is_empty() && !k.bytes().any(|c| c.is_ascii_whitespace()),
                "invalid header"
            );
            match k.to_ascii_lowercase().as_str() {
                "host" => ensure!(
                    host.replace(v.trim() == self.socket.local_addr()?.to_string())
                        .is_none(),
                    "duplicate host"
                ),
                "origin" => ensure!(
                    origin
                        .replace(v.trim() == format!("http://{}", self.socket.local_addr()?))
                        .is_none(),
                    "duplicate origin"
                ),
                "content-type" => ensure!(
                    content_type
                        .replace(v.trim() == "application/json")
                        .is_none(),
                    "duplicate content type"
                ),
                "content-length" => {
                    ensure!(length.is_none(), "ambiguous length");
                    length = Some(v.trim().parse::<usize>()?)
                }
                "transfer-encoding" => bail!("unsupported transfer"),
                _ => {}
            }
        }
        ensure!(host == Some(true), "invalid host");
        let (content_type, bytes) = match (method, route) {
            ("GET", "index.html") => ("text/html", self.html.as_slice()),
            ("GET", "frame.html") => (
                "text/html",
                self.frame.as_deref().context("no bound frame")?,
            ),
            ("GET", "hunin.js") if self.prepared => (
                "text/javascript",
                if self.writer.is_some() {
                    include_bytes!("../../sdk/browser/hunin.js").as_slice()
                } else {
                    b"globalThis.observe = () => {};".as_slice()
                },
            ),
            ("GET", "probe.js" | "worker.js") => (
                "text/javascript",
                self.scripts
                    .iter_mut()
                    .find(|s| s.route == route)
                    .context("no script")?
                    .serve()?,
            ),
            ("POST", "events" | "calls") if origin == Some(true) && content_type == Some(true) => {
                let writer = if route == "calls" {
                    &mut self.calls
                } else {
                    &mut self.writer
                };
                let writer = writer.as_mut().context("channel disabled")?;
                let size = length
                    .filter(|&n| n <= 65536)
                    .context("invalid event size")?;
                let mut body = vec![0; size];
                reader.read_exact(&mut body)?;
                let mut row: Value = serde_json::from_slice(&body)?;
                ensure!(
                    row.is_object()
                        && row["context"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && s.len() <= 128),
                    "missing document context"
                );
                if route == "calls" {
                    let script = self
                        .scripts
                        .iter()
                        .find(|s| s.route == row["script"])
                        .context("unknown script")?;
                    let id = row["function"].as_u64().context("no function index")?;
                    let frame = script
                        .functions
                        .get(usize::try_from(id)?)
                        .context("unknown function")?;
                    row = json!({"kind":"event","name":"function_entries","unit":"count","value":1,
                        "method":"instrumented body entry","stack":[frame],"stack_scope":"entered function only",
                        "script":script.route,
                        "context":row["context"],"context_kind":row["context_kind"],
                        "sequence":row["sequence"],"source_ms":row["source_ms"],"origin_ms":row["origin_ms"],
                        "dropped":row["dropped"]});
                    if row["dropped"] == 1 {
                        row.as_object_mut().unwrap().remove("stack");
                        row.as_object_mut().unwrap().remove("value");
                        row["name"] = json!("call_budget_exhausted");
                        row["lost"] = json!(true);
                    }
                }
                if let Some(time) = row["source_ms"].as_f64().filter(|t| (0.0..9e9).contains(t)) {
                    row["source_ns"] = json!((time * 1_000_000.0).round() as u64);
                    row["clock"] = json!(format!(
                        "performance.now/{}",
                        row["context"].as_str().unwrap()
                    ));
                }
                row["pid"] = json!(pid);
                row["producer"] = row["context"].clone();
                row["scope"] = json!(if row["context_kind"] == "worker" {
                    "browser_worker"
                } else {
                    "browser_document"
                });
                row["pid_scope"] = json!(if self.safari {
                    "Node WebDriver coordinator only, renderer unknown"
                } else {
                    "browser launch, renderer unknown"
                });
                let mut line = serde_json::to_vec(&row)?;
                line.push(b'\n');
                ensure!(
                    writer.metadata()?.len() + line.len() as u64 <= 16 * 1024 * 1024,
                    "SDK stream full"
                );
                writer.write_all(&line)?;
                stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")?;
                return Ok(());
            }
            _ => bail!("unknown operation"),
        };
        let ancestors = if route == "frame.html" {
            "self"
        } else {
            "none"
        };
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'self'; script-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors '{ancestors}'; base-uri 'none'; form-action 'none'\r\nX-Content-Type-Options: nosniff\r\nContent-Type: {content_type}; charset=utf-8\r\nContent-Length: {}\r\n\r\n",
            bytes.len()
        )?;
        stream.write_all(bytes)?;
        Ok(())
    }
    pub fn serve(mut self, pid: u32) -> Receiver {
        let done = Arc::new(AtomicBool::new(false));
        let stop = done.clone();
        let job = thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                match self.socket.accept() {
                    Ok((socket, _)) => {
                        let _ = self.handle(socket, pid);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(_) => break,
                }
            }
        });
        Receiver {
            done,
            job: Some(job),
        }
    }
}
pub(crate) struct Receiver {
    done: Arc<AtomicBool>,
    job: Option<thread::JoinHandle<()>>,
}
impl Drop for Receiver {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(job) = self.job.take() {
            let _ = job.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Page {
        Page {
            socket: TcpListener::bind(("127.0.0.1", 0)).unwrap(),
            prefix: "/channel/".to_owned(),
            html: vec![],
            scripts: vec![],
            frame: None,
            prepared: false,
            calls: None,
            writer: Some(tempfile::tempfile().unwrap()),
            safari: false,
        }
    }

    #[test]
    fn rejects_ambiguous_headers_and_oversized_lines() {
        let mut page = page();
        let addr = page.socket.local_addr().unwrap();
        for duplicate in [
            format!("Host: {addr}"),
            format!("Origin: http://{addr}"),
            "Content-Type: application/json".to_owned(),
            String::new(),
        ] {
            let mut client = TcpStream::connect(addr).unwrap();
            let (server, _) = page.socket.accept().unwrap();
            write!(client,"GET /channel/index.html HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/json\r\n{duplicate}\r\n").unwrap();
            if !duplicate.is_empty() {
                client.write_all(b"\r\n").unwrap();
                assert!(page.handle(server, 1).is_err());
            } else {
                page.handle(server, 1).unwrap();
                let mut response = String::new();
                client.read_to_string(&mut response).unwrap();
                for header in [
                    "nosniff",
                    "frame-ancestors 'none'",
                    "base-uri 'none'",
                    "form-action 'none'",
                ] {
                    assert!(response.contains(header), "{response}");
                }
            }
        }
        let mut client = TcpStream::connect(addr).unwrap();
        let (server, _) = page.socket.accept().unwrap();
        client.write_all(&[b'a'; 2048]).unwrap();
        assert!(
            page.handle(server, 1)
                .unwrap_err()
                .to_string()
                .contains("oversized")
        );
    }

    #[test]
    fn trickle_cannot_reset_request_deadline() {
        let mut page = page();
        let mut client = TcpStream::connect(page.socket.local_addr().unwrap()).unwrap();
        let (server, _) = page.socket.accept().unwrap();
        let writer = thread::spawn(move || {
            for _ in 0..30 {
                if client.write_all(b"x").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(40));
            }
        });
        let start = Instant::now();
        assert!(page.handle(server, 1).is_err());
        assert!(start.elapsed() < Duration::from_millis(850));
        writer.join().unwrap();
    }
}
