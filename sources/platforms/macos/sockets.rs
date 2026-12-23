//! Descriptor snapshots from the selected process. The application keeps
//! ownership: no descriptor is duplicated and no socket operation is issued.
use super::*;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Default)]
#[repr(C)]
struct Reading {
    generation: u64,
    queued_in: u32,
    queued_out: u32,
    limit_in: u32,
    limit_out: u32,
    protocol: i32,
    family: i32,
    tcp_state: i32,
    error: i32,
    local_port: u16,
    peer_port: u16,
    local: [u8; 16],
    peer: [u8; 16],
}

unsafe extern "C" {
    fn hunin_read_socket(pid: i32, fd: i32, out: *mut Reading, size: usize) -> i32;
}

fn endpoint(family: i32, raw: [u8; 16]) -> IpAddr {
    if family == libc::AF_INET {
        Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3]).into()
    } else {
        Ipv6Addr::from(raw).into()
    }
}

fn observe(pid: i32, fd: i32) -> Result<Option<Value>> {
    let mut v = Reading::default();
    // The shim checks the output size and the kernel reply size before use.
    let status = unsafe { hunin_read_socket(pid, fd, &mut v, mem::size_of::<Reading>()) };
    if status == 0 {
        return Ok(None);
    }
    ensure!(
        status == 1,
        "socket read failed: {}",
        io::Error::from_raw_os_error(-status)
    );
    let tcp = v.protocol == libc::IPPROTO_TCP;
    let state = match v.tcp_state {
        0 => "closed",
        1 => "listen",
        2 => "syn_sent",
        3 => "syn_received",
        4 => "established",
        5 => "close_wait",
        6 => "fin_wait_1",
        7 => "closing",
        8 => "last_ack",
        9 => "fin_wait_2",
        10 => "time_wait",
        _ => "unknown",
    };
    let remote = endpoint(v.family, v.peer);
    let has_peer = v.peer_port != 0 || !remote.is_unspecified();
    Ok(Some(json!({
        "name":"socket_queue","scope":"descriptor","kind":"event","quantity":"gauge",
        "fd":fd,"protocol":if tcp {"tcp"}else{"udp"},"family":if v.family==libc::AF_INET {"ipv4"} else {"ipv6"},
        "local_address":endpoint(v.family,v.local),"local_port":v.local_port,
        "remote_address":has_peer.then_some(remote),"remote_port":has_peer.then_some(v.peer_port),
        "state":tcp.then_some(state),"state_code":tcp.then_some(v.tcp_state),"socket_error":v.error,
        "socket_generation":v.generation,
        "receive_queue_bytes":v.queued_in,"send_queue_bytes":v.queued_out,
        "receive_high_water_bytes":v.limit_in,"send_high_water_bytes":v.limit_out,
        "units":{"receive_queue_bytes":"bytes","send_queue_bytes":"bytes",
          "receive_high_water_bytes":"bytes","send_high_water_bytes":"bytes"},
        "provider":"PROC_PIDFDSOCKETINFO","definition":"per descriptor at read time. aliases can share one socket"
    })))
}

pub(crate) fn rows(root: &Instance) -> Result<Vec<Value>> {
    let start = sample(root.pid)?.instance;
    root.verify(&start)?;
    let pid = root.pid as i32;
    let mut fds = vec![
        libc::proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0
        };
        2048
    ];
    let size = mem::size_of_val(fds.as_slice()) as i32;
    // PROC_PIDLISTFDS returns the byte length written into the descriptor array.
    // libproc can return zero both on error and for a process with no open fds.
    let n = unsafe {
        *libc::__error() = 0;
        libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), size)
    };
    let error = io::Error::last_os_error();
    ensure!(
        n > 0 || (n == 0 && error.raw_os_error() == Some(0)),
        "descriptor list unavailable: {error}"
    );
    ensure!(
        n <= size && n % libc::PROC_PIDLISTFD_SIZE == 0,
        "invalid descriptor list size: {n}"
    );
    fds.truncate((n / libc::PROC_PIDLISTFD_SIZE) as usize);
    let mut skipped = 0;
    let mut unreadable = 0;
    let mut reason = None;
    let mut rows = vec![];
    let mut sockets = 0;
    for fd in fds
        .iter()
        .filter(|entry| entry.proc_fdtype == libc::PROX_FDTYPE_SOCKET as u32)
    {
        sockets += 1;
        if sockets > 256 {
            skipped += 1;
            continue;
        }
        match observe(pid, fd.proc_fd) {
            Ok(Some(row)) => rows.push(row),
            Ok(None) => (),
            Err(e) => {
                unreadable += 1;
                reason.get_or_insert_with(|| e.to_string());
            }
        }
    }
    let end = sample(root.pid)?.instance;
    start.verify(&end)?;
    ensure!(
        start.image_id == end.image_id && start.image == end.image,
        "image changed during socket snapshot"
    );
    let incomplete = n == size || skipped > 0 || unreadable > 0;
    rows.push(json!({"kind":"event","scope":"process","name":if incomplete{"sockets_incomplete"}else{"socket_snapshot"},
        "quantity":"gauge","units":{"descriptors_scanned":"descriptors",
          "observed_inet_descriptors":"descriptors","skipped":"descriptors","unreadable":"descriptors"},
        "descriptors_scanned":fds.len(),"descriptor_list_at_limit":n==size,
        "observed_inet_descriptors":rows.len(),"skipped":skipped,"unreadable":unreadable,
        "reason":if incomplete{Some(reason.as_deref().unwrap_or("socket snapshot limit reached"))}else{None}}));
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream, UdpSocket},
        os::fd::AsRawFd,
    };

    #[test]
    fn probes_leave_loopback_peers_and_queued_data_untouched() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, client_addr) = listener.accept().unwrap();
        server
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        client.write_all(&[77; 1777]).unwrap();
        let mut bytes = [0; 1777];
        assert!(server.peek(&mut bytes).unwrap() > 0);
        let datagram = UdpSocket::bind("127.0.0.1:0").unwrap();
        let own = sample(std::process::id()).unwrap().instance;
        let data = rows(&own).unwrap();
        let fd = |n: i32| data.iter().find(|r| r["fd"] == n).unwrap();
        let accepted = fd(server.as_raw_fd());
        assert_eq!(accepted["remote_port"], client_addr.port());
        assert_eq!(
            accepted["local_port"],
            listener.local_addr().unwrap().port()
        );
        assert_eq!(accepted["local_address"], "127.0.0.1");
        assert_eq!(accepted["state"], "established");
        assert_eq!(accepted["receive_queue_bytes"], 1777);
        assert_eq!(fd(listener.as_raw_fd())["state"], "listen");
        assert!(fd(listener.as_raw_fd())["remote_port"].is_null());
        assert_eq!(fd(datagram.as_raw_fd())["protocol"], "udp");
        assert_eq!(
            fd(datagram.as_raw_fd())["local_port"],
            datagram.local_addr().unwrap().port()
        );
        assert!(fd(datagram.as_raw_fd())["remote_address"].is_null());
        server.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, [77; 1777]);
        assert_eq!(
            observe(own.pid as i32, server.as_raw_fd())
                .unwrap()
                .unwrap()["receive_queue_bytes"],
            0
        );
        let mut replaced = own;
        replaced.lifetime.push('x');
        assert!(rows(&replaced).is_err());
    }
}
