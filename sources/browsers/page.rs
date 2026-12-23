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
    script: Option<Vec<u8>>,
    writer: Option<File>,
    safari: bool,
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
        Ok(Some(Self {
            socket,
            prefix: format!("/{}/", token()?),
            html: input(page)?,
            script: binding.get("browser_script").map(input).transpose()?,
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
            ("GET", "hunin.js") => (
                "text/javascript",
                if self.writer.is_some() {
                    include_bytes!("../../sdk/browser/hunin.js").as_slice()
                } else {
                    b"globalThis.observe = () => {};".as_slice()
                },
            ),
            ("GET", "probe.js") => (
                "text/javascript",
                self.script.as_deref().context("no script")?,
            ),
            ("POST", "events") if origin == Some(true) && content_type == Some(true) => {
                let writer = self.writer.as_mut().context("SDK disabled")?;
                let size = length
                    .filter(|&n| n <= 65536)
                    .context("invalid event size")?;
                let mut body = vec![0; size];
                reader.read_exact(&mut body)?;
                let mut row: Value = serde_json::from_slice(&body)?;
                ensure!(
                    row.is_object() && row["context"].is_string(),
                    "missing document context"
                );
                row["pid"] = json!(pid);
                row["scope"] = json!("browser_document");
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
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'self'; script-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\nX-Content-Type-Options: nosniff\r\nContent-Type: {content_type}; charset=utf-8\r\nContent-Length: {}\r\n\r\n",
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
            script: None,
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
