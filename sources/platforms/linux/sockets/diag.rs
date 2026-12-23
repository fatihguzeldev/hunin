// Linux UAPI inet_diag.h and tcp.h. Issue one exact lookup for a socket
// already matched to a selected FD. No dump, cross-namespace traversal,
// descriptor duplication, active connection or payload inspection.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    io, mem,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

const DIAG: u16 = 20; // SOCK_DIAG_BY_FAMILY
const INFO: u16 = 2; // INET_DIAG_INFO

fn request(row: &Value) -> Result<[u8; 72]> {
    let mut data = [0; 72]; // nlmsghdr + inet_diag_req_v2
    data[..4].copy_from_slice(&72u32.to_ne_bytes());
    data[4..6].copy_from_slice(&DIAG.to_ne_bytes());
    data[6..8].copy_from_slice(&1u16.to_ne_bytes()); // NLM_F_REQUEST
    data[8..12].copy_from_slice(&1u32.to_ne_bytes());
    let v6 = row["family"] == "ipv6";
    data[16] = if v6 { libc::AF_INET6 } else { libc::AF_INET } as u8;
    data[17] = libc::IPPROTO_TCP as u8;
    data[18] = 1 << (INFO - 1);
    data[20..24].fill(255);
    for (side, port_at, address_at) in [("local", 24, 28), ("remote", 26, 44)] {
        let ip: IpAddr = row[format!("{side}_address")]
            .as_str()
            .context("missing TCP address")?
            .parse()?;
        ensure!(ip.is_ipv6() == v6, "TCP address family changed");
        let port = u16::try_from(
            row[format!("{side}_port")]
                .as_u64()
                .context("missing port")?,
        )?;
        ensure!(port != 0 && !ip.is_unspecified(), "unbound TCP endpoint");
        data[port_at..port_at + 2].copy_from_slice(&port.to_be_bytes());
        match ip {
            IpAddr::V4(ip) => data[address_at..address_at + 4].copy_from_slice(&ip.octets()),
            IpAddr::V6(ip) => data[address_at..address_at + 16].copy_from_slice(&ip.octets()),
        }
    }
    data[64..72].fill(255); // INET_DIAG_NOCOOKIE until a verified reply
    Ok(data)
}

fn tcp_info(bytes: &[u8]) -> Result<Value> {
    ensure!(
        (104..=1024).contains(&bytes.len()) && bytes[0] == 1,
        "TCP state changed or truncated TCP_INFO"
    );
    let mut info = json!({"provider":"NETLINK_SOCK_DIAG INET_DIAG_INFO","format":"struct tcp_info",
        "length":bytes.len(),"endianness":if cfg!(target_endian="little"){"little"}else{"big"},
        "base64":STANDARD.encode(bytes),"scope":"socket","window":"TCP connection, including before recording",
        "meaning":"transport observations only. unrelated writers sharing the socket can contribute. RTT is smoothed and retransmissions can wrap"});
    for (name, offset, width, unit, quantity) in [
        ("tcpi_rto", 8, 4, "us", "gauge"),
        ("tcpi_snd_mss", 16, 4, "bytes", "gauge"),
        ("tcpi_unacked", 24, 4, "segments", "gauge"),
        ("tcpi_lost", 32, 4, "segments", "gauge"),
        ("tcpi_retrans", 36, 4, "segments", "gauge"),
        ("tcpi_rtt", 68, 4, "us", "gauge"),
        ("tcpi_rttvar", 72, 4, "us", "gauge"),
        ("tcpi_snd_cwnd", 80, 4, "segments", "gauge"),
        ("tcpi_total_retrans", 100, 4, "segments", "cumulative"),
        ("tcpi_bytes_acked", 120, 8, "bytes", "cumulative"),
        ("tcpi_bytes_received", 128, 8, "bytes", "cumulative"),
        ("tcpi_segs_out", 136, 4, "segments", "cumulative"),
        ("tcpi_segs_in", 140, 4, "segments", "cumulative"),
        ("tcpi_notsent_bytes", 144, 4, "bytes", "gauge"),
        ("tcpi_min_rtt", 148, 4, "us", "gauge"),
        ("tcpi_data_segs_in", 152, 4, "segments", "cumulative"),
        ("tcpi_data_segs_out", 156, 4, "segments", "cumulative"),
        ("tcpi_delivery_rate", 160, 8, "bytes/s", "gauge"),
        ("tcpi_busy_time", 168, 8, "us", "cumulative"),
        ("tcpi_rwnd_limited", 176, 8, "us", "cumulative"),
        ("tcpi_sndbuf_limited", 184, 8, "us", "cumulative"),
        ("tcpi_bytes_sent", 200, 8, "bytes", "cumulative"),
        ("tcpi_bytes_retrans", 208, 8, "bytes", "cumulative"),
        ("tcpi_snd_wnd", 228, 4, "bytes", "gauge"),
    ] {
        let Some(data) = bytes.get(offset..offset + width) else {
            continue;
        };
        let value = if width == 8 {
            u64::from_ne_bytes(data.try_into()?)
        } else {
            u64::from(u32::from_ne_bytes(data.try_into()?))
        };
        info[quantity][name] = json!(value);
        info["units"][quantity][name] = json!(unit);
    }
    Ok(info)
}

fn decode(data: &[u8], sent: &[u8; 72], inode: u64) -> Result<Value> {
    ensure!(
        data.len() >= 20 && data[8..12] == sent[8..12],
        "unexpected diagnostic response"
    );
    let total = u32::from_ne_bytes(data[..4].try_into()?) as usize;
    ensure!(total == data.len(), "invalid netlink message length");
    let kind = u16::from_ne_bytes(data[4..6].try_into()?);
    if kind == libc::NLMSG_ERROR as u16 {
        let code = i32::from_ne_bytes(data[16..20].try_into()?);
        bail!(
            "socket diagnostic: {}",
            io::Error::from_raw_os_error(code.saturating_neg())
        );
    }
    // inet_diag_msg followed by four-byte aligned netlink attributes.
    ensure!(
        kind == DIAG
            && data.len() >= 88
            && data[16] == sent[16]
            && data[17] == 1
            && data[20..56] == sent[24..60]
            && u64::from(u32::from_ne_bytes(data[84..88].try_into()?)) == inode,
        "TCP state, endpoint or socket inode changed"
    );
    let mut rest = &data[88..];
    let mut info = None;
    while !rest.is_empty() {
        ensure!(rest.len() >= 4, "short socket diagnostic attribute");
        let n = usize::from(u16::from_ne_bytes(rest[..2].try_into()?));
        ensure!(
            n >= 4 && n.next_multiple_of(4) <= rest.len(),
            "invalid socket diagnostic attribute"
        );
        if u16::from_ne_bytes(rest[2..4].try_into()?) == INFO {
            ensure!(info.is_none(), "duplicate TCP_INFO attribute");
            info = Some(tcp_info(&rest[4..n])?);
        }
        rest = &rest[n.next_multiple_of(4)..];
    }
    let mut info = info.context("TCP_INFO unavailable")?;
    info["interface"] = json!(u32::from_ne_bytes(data[56..60].try_into()?));
    if data[60..68] != [255; 8] {
        let lo = u32::from_ne_bytes(data[60..64].try_into()?);
        let hi = u32::from_ne_bytes(data[64..68].try_into()?);
        info["socket_cookie"] = json!((u64::from(hi) << 32) | u64::from(lo));
    }
    Ok(info)
}

pub(super) fn read(row: &Value, inode: u64) -> Result<Value> {
    let req = request(row)?;
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            libc::NETLINK_SOCK_DIAG,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut addr: libc::sockaddr_nl = unsafe { mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    let mut len = mem::size_of_val(&addr) as libc::socklen_t;
    let count = unsafe {
        libc::sendto(
            fd.as_raw_fd(),
            req.as_ptr().cast(),
            req.len(),
            0,
            std::ptr::from_ref(&addr).cast(),
            len,
        )
    };
    if count < 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(count as usize == req.len(), "short diagnostic request");
    let mut reply = [0u8; 4096];
    let n = unsafe {
        libc::recvfrom(
            fd.as_raw_fd(),
            reply.as_mut_ptr().cast(),
            reply.len(),
            libc::MSG_TRUNC,
            std::ptr::from_mut(&mut addr).cast(),
            &mut len,
        )
    };
    if n < 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(
        n as usize <= reply.len()
            && len as usize == mem::size_of_val(&addr)
            && addr.nl_family == libc::AF_NETLINK as libc::sa_family_t
            && addr.nl_pid == 0
            && addr.nl_groups == 0,
        "truncated or non-kernel socket response"
    );
    decode(&reply[..n as usize], &req, inode)
}

#[test]
fn socket_data_needs_the_exact_tuple_and_inode() {
    let req=request(&json!({"family":"ipv6","local_address":"::1","local_port":100,"remote_address":"::1","remote_port":777})).unwrap();
    let mut reply = [0u8; 196];
    reply[..4].copy_from_slice(&196u32.to_ne_bytes());
    reply[4..6].copy_from_slice(&DIAG.to_ne_bytes());
    reply[8..12].copy_from_slice(&1u32.to_ne_bytes());
    reply[16] = libc::AF_INET6 as _;
    reply[17] = 1;
    reply[20..56].copy_from_slice(&req[24..60]);
    reply[84..88].copy_from_slice(&99u32.to_ne_bytes());
    reply[88..90].copy_from_slice(&108u16.to_ne_bytes());
    reply[90..92].copy_from_slice(&INFO.to_ne_bytes());
    reply[92] = 1;
    reply[192..196].copy_from_slice(&7u32.to_ne_bytes());
    let info = decode(&reply, &req, 99).unwrap();
    assert_eq!(info["cumulative"]["tcpi_total_retrans"], 7);
    assert!(info["cumulative"].get("tcpi_bytes_acked").is_none());
    assert!(decode(&reply, &req, 98).is_err());
    for n in 0..reply.len() {
        assert!(decode(&reply[..n], &req, 99).is_err());
    }
    reply[20] ^= 1;
    assert!(decode(&reply, &req, 99).is_err());
}
