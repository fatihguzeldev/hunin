//! Require both the listening socket and the accepted reverse tuple to belong
//! to the bound same-user process. No application bytes precede the second check.
#[cfg(windows)]
use super::owns_tcp as owns;
use super::{Instance, sample};
use anyhow::{Result, ensure};
use std::{
    net::{Ipv4Addr, TcpStream},
    time::Instant,
};

pub(crate) fn connect(owner: &Instance, port: u16, deadline: Instant) -> Result<TcpStream> {
    let verify = || -> Result<()> {
        let current = sample(owner.pid)?.instance;
        owner.verify(&current)?;
        ensure!(
            (cfg!(windows) || owner.image_id.is_some())
                && current.image_id == owner.image_id
                && owner.image == current.image,
            "listener process image changed"
        );
        Ok(())
    };
    verify()?;
    ensure!(
        owns(owner.pid, port, None, deadline)?,
        "selected process does not own this loopback listener"
    );
    verify()?;
    let socket = TcpStream::connect_timeout(
        &(Ipv4Addr::LOCALHOST, port).into(),
        deadline.saturating_duration_since(Instant::now()),
    )?;
    let local = socket.local_addr()?.port();
    loop {
        if owns(owner.pid, port, Some(local), deadline)? {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "accepted socket owner unconfirmed"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    verify()?;
    Ok(socket)
}

// MIB_TCPTABLE_OWNER_PID has a DWORD count and six DWORDs per row.
// Both IPv4 addresses and the low 16 bits of ports are in network byte order.
#[cfg(any(windows, test))]
pub(super) fn windows_owner(words: &[u32], pid: u32, port: u16, peer: Option<u16>) -> Result<bool> {
    let Some((&count, table)) = words.split_first() else {
        anyhow::bail!("empty TCP ownership table")
    };
    ensure!(
        count as usize <= table.len() / 6,
        "short TCP ownership table"
    );
    let local = u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets());
    let matches = table.chunks_exact(6).take(count as usize).any(|row| {
        row[5] == pid
            && row[1] == local
            && u16::from_be(row[2] as u16) == port
            && match peer {
                None => row[0] == 2,
                Some(remote) => {
                    row[0] == 5 && row[3] == local && u16::from_be(row[4] as u16) == remote
                }
            }
    });
    Ok(matches)
}

#[cfg(target_os = "linux")]
fn owns(pid: u32, port: u16, peer: Option<u16>, deadline: Instant) -> Result<bool> {
    use std::{
        fs,
        io::{BufRead, BufReader},
    };
    let local = format!("0100007F:{port:04X}");
    let remote = peer
        .map(|p| format!("0100007F:{p:04X}"))
        .unwrap_or_else(|| "00000000:0000".into());
    let state = if peer.is_some() { "01" } else { "0A" };
    let uid = unsafe { libc::geteuid() }.to_string();
    for line in BufReader::new(fs::File::open("/proc/net/tcp")?)
        .lines()
        .take(100_000)
    {
        ensure!(Instant::now() < deadline, "listener check expired");
        let line = line?;
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        if fields.len() < 10
            || fields[1] != local
            || fields[2] != remote
            || fields[3] != state
            || fields[7] != uid
            || fields[9] == "0"
        {
            continue;
        }
        let socket = std::path::PathBuf::from(format!("socket:[{}]", fields[9]));
        for fd in fs::read_dir(format!("/proc/{pid}/fd"))?.take(65536) {
            ensure!(Instant::now() < deadline, "socket owner check expired");
            if fs::read_link(fd?.path()).is_ok_and(|s| s == socket) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(target_os = "macos")]
fn owns(pid: u32, port: u16, peer: Option<u16>, deadline: Instant) -> Result<bool> {
    use std::{
        io::Read,
        process::{Command, Stdio},
    };
    let state = if peer.is_some() {
        "-sTCP:ESTABLISHED"
    } else {
        "-sTCP:LISTEN"
    };
    let mut child = Command::new("/usr/sbin/lsof")
        .env_clear()
        .args([
            "-nP",
            "-a",
            "-p",
            &pid.to_string(),
            "-u",
            &unsafe { libc::geteuid() }.to_string(),
            &format!("-iTCP:{port}"),
            state,
            "-Fn",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    // Only numeric matches from this process. If output fills the pipe, fail closed.
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("socket ownership check expired")
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let mut listing = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .take(65537)
        .read_to_string(&mut listing)?;
    ensure!(listing.len() <= 65536, "socket ownership result too large");
    let mut endpoint = format!("n127.0.0.1:{port}");
    if let Some(p) = peer {
        endpoint.push_str(&format!("->127.0.0.1:{p}"));
    }
    Ok(listing.lines().next() == Some(format!("p{pid}").as_str())
        && listing.lines().any(|s| s == endpoint))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_requires_specific_owner_state_and_both_loopback_endpoints() {
        let local = u32::from_ne_bytes([127, 0, 0, 1]);
        let listen = [1, 2, local, u32::from(9222u16.to_be()), 0, 0, 111];
        assert!(windows_owner(&listen, 111, 9222, None).unwrap());
        assert!(!windows_owner(&listen, 112, 9222, None).unwrap());
        assert!(!windows_owner(&listen, 111, 9222, Some(8000)).unwrap());
        let established = [
            1,
            5,
            local,
            listen[3],
            local,
            u32::from(8000u16.to_be()),
            111,
        ];
        assert!(windows_owner(&established, 111, 9222, Some(8000)).unwrap());
        for col in 1..=6 {
            let mut mismatch = established;
            mismatch[col] = 0;
            assert!(!windows_owner(&mismatch, 111, 9222, Some(8000)).unwrap());
        }
        assert!(!windows_owner(&established, 111, 9222, None).unwrap());
        assert!(windows_owner(&established[..6], 111, 9222, Some(8000)).is_err());
    }
    #[test]
    fn validates_each_end_of_a_bound_loopback_socket() {
        let server = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let pid = std::process::id();
        let endpoint = server.local_addr().unwrap().port();
        let until = Instant::now() + std::time::Duration::from_secs(3);
        assert!(owns(pid, endpoint, None, until).unwrap());
        let client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        let (accepted, peer) = server.accept().unwrap();
        assert!(owns(pid, endpoint, Some(peer.port()), until).unwrap());
        assert!(!owns(pid, endpoint, Some(endpoint), until).unwrap());
        drop((accepted, client));
    }
}
