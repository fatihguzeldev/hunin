// Serve only approved bytes for this single launch. No filesystem routing,
// proxying, project access or executable requests on this listener.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

pub(crate) struct Page {
    socket: TcpListener,
    prefix: String,
    html: Vec<u8>,
    script: Option<Vec<u8>>,
    writer: File,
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
            writer: fs::OpenOptions::new()
                .append(true)
                .open(dir.join("sdk.jsonl"))?,
        }))
    }
    pub fn url(&self) -> Result<String> {
        Ok(format!(
            "http://{}{}index.html",
            self.socket.local_addr()?,
            self.prefix
        ))
    }
    fn handle(&mut self, mut stream: TcpStream, pid: u32) -> Result<()> {
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_millis(200)))?;
        stream.set_write_timeout(Some(Duration::from_millis(200)))?;
        let mut reader = BufReader::new((&stream).take(81920));
        let mut request = String::new();
        reader.read_line(&mut request)?;
        let mut words = request.split_ascii_whitespace();
        let method = words.next().context("missing method")?;
        let route = words
            .next()
            .and_then(|s| s.strip_prefix(&self.prefix))
            .context("unknown channel")?;
        let mut length = None;
        let mut host = false;
        let mut origin = false;
        let mut content_type = false;
        let start = std::time::Instant::now();
        loop {
            let mut line = String::new();
            ensure!(
                reader.read_line(&mut line)? > 0 && start.elapsed() < Duration::from_millis(300),
                "incomplete header"
            );
            if line == "\r\n" {
                break;
            }
            let (k, v) = line.split_once(':').context("header")?;
            match k.to_ascii_lowercase().as_str() {
                "host" => host = v.trim() == self.socket.local_addr()?.to_string(),
                "origin" => origin = v.trim() == format!("http://{}", self.socket.local_addr()?),
                "content-type" => content_type = v.trim() == "application/json",
                "content-length" => {
                    ensure!(length.is_none(), "ambiguous length");
                    length = Some(v.trim().parse::<usize>()?)
                }
                "transfer-encoding" => bail!("unsupported transfer"),
                _ => {}
            }
        }
        ensure!(host, "invalid host");
        let (content_type, bytes) = match (method, route) {
            ("GET", "index.html") => ("text/html", self.html.as_slice()),
            ("GET", "hunin.js") => (
                "text/javascript",
                include_bytes!("../../sdk/browser/hunin.js").as_slice(),
            ),
            ("GET", "probe.js") => (
                "text/javascript",
                self.script.as_deref().context("no script")?,
            ),
            ("POST", "events") if origin && content_type => {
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
                row["pid_scope"] = json!("browser launch, renderer unknown");
                let mut line = serde_json::to_vec(&row)?;
                line.push(b'\n');
                ensure!(
                    self.writer.metadata()?.len() + line.len() as u64 <= 16 * 1024 * 1024,
                    "SDK stream full"
                );
                self.writer.write_all(&line)?;
                stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")?;
                return Ok(());
            }
            _ => bail!("unknown operation"),
        };
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'self'; script-src 'self' 'unsafe-inline'; connect-src 'self'\r\nContent-Type: {content_type}; charset=utf-8\r\nContent-Length: {}\r\n\r\n",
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
