use std::{
    cell::Cell,
    env,
    fs::OpenOptions,
    io::Write,
    sync::{Mutex, OnceLock},
    time::Instant,
};

static ORIGIN: OnceLock<Instant> = OnceLock::new();
static WRITER: Mutex<()> = Mutex::new(());
thread_local! {static SEQUENCE: Cell<u64> = const { Cell::new(0) };}

/// Supply a one-line list of JSON members from a trusted encoder.
pub fn observe(members: &str) -> std::io::Result<()> {
    let Some(path) = env::var_os("HUNIN_SDK") else {
        return Ok(());
    };
    if members.contains(['\r', '\n']) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let _guard = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let seq = SEQUENCE.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    let worker = std::thread::current().id();
    let ns = ORIGIN.get_or_init(Instant::now).elapsed().as_nanos();
    let row = format!(
        "{{\"pid\":{},\"worker\":\"{worker:?}\",\"producer\":\"{worker:?}\",\"sequence\":{seq},\"source_ns\":{ns},\"clock\":\"Instant\",{members}}}\n",
        std::process::id()
    );
    OpenOptions::new()
        .append(true)
        .open(path)?
        .write_all(row.as_bytes())
}
