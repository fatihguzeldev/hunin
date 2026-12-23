// Keep draining both pipes even after the retention limit or an early stop.
// A descendant holding a pipe must not keep the recording open.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    io::{ErrorKind, Read},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

const LIMIT: usize = 1 << 20;
#[derive(Default)]
struct Prefix {
    data: Vec<u8>,
    omitted: u64,
    error: Option<String>,
}
pub(crate) struct Output {
    prefix: Arc<Mutex<Prefix>>,
    complete: mpsc::Receiver<()>,
}
impl Output {
    pub fn drain(mut pipe: impl Read + Send + 'static) -> Self {
        let prefix = Arc::new(Mutex::new(Prefix::default()));
        let output = prefix.clone();
        let (finish, complete) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = [0u8; 16384];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut prefix = output.lock().unwrap();
                        let keep = n.min(LIMIT - prefix.data.len());
                        prefix.data.extend_from_slice(&buf[..keep]);
                        prefix.omitted += (n - keep) as u64;
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) => {
                        output.lock().unwrap().error = Some(e.to_string());
                        break;
                    }
                }
            }
            let _ = finish.send(());
        });
        Self { prefix, complete }
    }
    pub fn report(self, execution: &mut Value, name: &str, exited: bool) {
        let complete = if exited {
            self.complete
                .recv_timeout(Duration::from_millis(100))
                .is_ok()
        } else {
            self.complete.try_recv().is_ok()
        };
        let prefix = self.prefix.lock().unwrap();
        execution[name] = match std::str::from_utf8(&prefix.data) {
            Ok(s) => json!(s),
            Err(_) => json!({"base64":STANDARD.encode(&prefix.data)}),
        };
        execution[format!("{name}_omitted_bytes")] = json!(prefix.omitted);
        execution[format!("{name}_truncated")] =
            json!(!complete || prefix.omitted > 0 || prefix.error.is_some());
        if let Some(error) = &prefix.error {
            execution[format!("{name}_error")] = json!(error);
        }
    }
}
