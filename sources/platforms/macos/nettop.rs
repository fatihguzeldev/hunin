//! Each read owns one short-lived nettop process. Check target lifetime
//! and credentials around execution, before exposing any output.
use super::*;
use hunin_native_formats::nettop::{COLUMNS, MAX_BYTES, snapshot};
use std::{
    io::Read,
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn read_once(pid: u32) -> Result<Vec<u8>> {
    let (reader, writer) = UnixStream::pair()?;
    reader.set_nonblocking(true)?;
    let mut reader = reader.take((MAX_BYTES + 1) as u64);
    let started = Instant::now();
    let mut child = Command::new("/usr/bin/nettop")
        .env_clear()
        .env("LC_ALL", "C")
        .args(["-n", "-x", "-L", "1", "-p", &pid.to_string(), "-J", COLUMNS])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(OwnedFd::from(writer))
        .spawn()?;
    let result = (|| {
        let mut bytes = Vec::new();
        loop {
            ensure!(
                started.elapsed() < Duration::from_millis(500),
                "nettop snapshot timed out"
            );
            // Drain while running so a long socket list cannot block the writer.
            let eof = match reader.read_to_end(&mut bytes) {
                Ok(_) => true,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
                Err(e) => return Err(e.into()),
            };
            ensure!(bytes.len() <= MAX_BYTES, "nettop output exceeds 1 MiB");
            if eof && let Some(status) = child.try_wait()? {
                ensure!(status.success(), "nettop failed: {status}");
                return Ok(bytes);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn check_user(pid: u32) -> Result<()> {
    let creds = bsd(pid)?;
    let uid = unsafe { libc::geteuid() };
    ensure!(
        creds.pbi_uid == uid && creds.pbi_ruid == uid,
        "nettop needs a same-user process"
    );
    Ok(())
}

pub(crate) fn rows(root: &Instance) -> Result<Vec<Value>> {
    let first = sample(root.pid)?.instance;
    root.verify(&first)?;
    check_user(root.pid)?;
    let data = read_once(root.pid)?;
    check_user(root.pid)?;
    let last = sample(root.pid)?.instance;
    first.verify(&last)?;
    ensure!(
        first.image == last.image && first.image_id == last.image_id,
        "image changed during nettop snapshot"
    );
    snapshot(&data, root.pid)
}

#[test]
fn reject_stale_lifetime_before_running_an_observer() {
    let mut target = sample(std::process::id()).unwrap().instance;
    target.lifetime.push('x');
    assert!(
        rows(&target)
            .unwrap_err()
            .to_string()
            .contains("instance changed")
    );
}
