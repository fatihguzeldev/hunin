//! The IP Helper tables are system-wide and transient. Select the
//! binding PID before constructing any endpoint or retaining a row.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Clone, Copy)]
pub(super) enum Table {
    Tcp4,
    Tcp6,
    Udp4,
    Udp6,
}

const LIMIT: usize = 256;

fn ip(words: &[u32]) -> IpAddr {
    if words.len() == 1 {
        return Ipv4Addr::from(words[0].to_ne_bytes()).into();
    }
    let mut octets = [0; 16];
    for (buf, word) in octets.chunks_exact_mut(4).zip(words) {
        buf.copy_from_slice(&word.to_ne_bytes());
    }
    Ipv6Addr::from(octets).into()
}

fn state(code: u32) -> &'static str {
    match code {
        1 => "closed",
        2 => "listen",
        3 => "syn_sent",
        4 => "syn_received",
        5 => "established",
        6 => "fin_wait_1",
        7 => "fin_wait_2",
        8 => "close_wait",
        9 => "closing",
        10 => "last_ack",
        11 => "time_wait",
        12 => "delete_tcb",
        _ => "unknown",
    }
}

impl Table {
    fn project(self, words: &[u32], pid: u32, rows: &mut Vec<Value>) -> Result<usize> {
        let (&count, table) = words.split_first().context("missing endpoint count")?;
        let width = match self {
            Self::Tcp4 => 6,
            Self::Tcp6 => 14,
            Self::Udp4 => 3,
            Self::Udp6 => 7,
        };
        ensure!(
            pid != 0 && count as usize <= table.len() / width,
            "invalid owner PID table"
        );
        let v6 = matches!(self, Self::Tcp6 | Self::Udp6);
        let mut matched = 0usize;
        for r in table.chunks_exact(width).take(count as usize) {
            if r[width - 1] != pid {
                continue;
            }
            matched += 1;
            if matched > LIMIT {
                continue;
            }

            // The IPv4 TCP structure puts state first. TCP6 places it
            // immediately before the PID. Neither UDP table has a peer.
            let (code, local, remote) = match self {
                Self::Tcp4 => (Some(r[0]), &r[1..3], Some(&r[3..5])),
                Self::Tcp6 => (Some(r[12]), &r[..6], Some(&r[6..12])),
                Self::Udp4 => (None, &r[..2], None),
                Self::Udp6 => (None, &r[..6], None),
            };
            let addr = |v: &[u32]| ip(&v[..if v6 { 4 } else { 1 }]);
            let port = |v: &[u32]| u16::from_be(v[v.len() - 1] as u16);
            let scope = |v: &[u32]| v6.then(|| u32::from_be(v[4]));
            // For listeners the entire remote endpoint is undefined.
            let peer =
                remote.filter(|v| code != Some(2) && (port(v) != 0 || !addr(v).is_unspecified()));
            rows.push(json!({
                "kind":"event","name":"socket_endpoint","scope":"endpoint","additive":false,
                "provider":if code.is_some() {"GetExtendedTcpTable"}else{"GetExtendedUdpTable"},
                "owner_pid":pid,"family":if v6 {"ipv6"}else{"ipv4"},
                "protocol":if code.is_some() {"tcp"}else{"udp"},
                "local_address":addr(local),"local_port":port(local),"local_scope_id":scope(local),
                "remote_address":peer.map(addr),"remote_port":peer.map(port),"remote_scope_id":peer.and_then(scope),
                "state":code.map(state),"state_code":code
            }));
        }
        Ok(matched.saturating_sub(LIMIT))
    }

    #[cfg(windows)]
    pub(super) fn read(self, deadline: Option<std::time::Instant>) -> Result<Vec<u32>> {
        use std::{io, mem};
        use windows_sys::Win32::{
            Foundation::ERROR_INSUFFICIENT_BUFFER,
            NetworkManagement::IpHelper::*,
            Networking::WinSock::{AF_INET, AF_INET6},
        };
        // The flexible arrays and their rows have DWORD alignment. Guard
        // the word offsets used by the portable decoder against SDK drift.
        const {
            assert!(mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table) == 4);
            assert!(mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table) == 4);
            assert!(mem::offset_of!(MIB_UDPTABLE_OWNER_PID, table) == 4);
            assert!(mem::offset_of!(MIB_UDP6TABLE_OWNER_PID, table) == 4);
            assert!(mem::size_of::<MIB_TCPROW_OWNER_PID>() == 24);
            assert!(mem::size_of::<MIB_TCP6ROW_OWNER_PID>() == 56);
            assert!(mem::size_of::<MIB_UDPROW_OWNER_PID>() == 12);
            assert!(mem::size_of::<MIB_UDP6ROW_OWNER_PID>() == 28);
            assert!(mem::offset_of!(MIB_TCP6ROW_OWNER_PID, dwState) == 48);
            assert!(MIB_TCP_STATE_LISTEN == 2 && MIB_TCP_STATE_ESTAB == 5);
        }
        let family = match self {
            Self::Tcp4 | Self::Udp4 => AF_INET,
            _ => AF_INET6,
        } as u32;
        let mut words = vec![0u32; 1024];
        for _ in 0..4 {
            ensure!(
                deadline.is_none_or(|at| std::time::Instant::now() < at),
                "socket ownership check expired"
            );
            let mut bytes = mem::size_of_val(words.as_slice()) as u32;
            let buffer = words.as_mut_ptr().cast();
            let status = unsafe {
                match self {
                    Self::Tcp4 | Self::Tcp6 => GetExtendedTcpTable(
                        buffer,
                        &mut bytes,
                        0,
                        family,
                        TCP_TABLE_OWNER_PID_ALL,
                        0,
                    ),
                    Self::Udp4 | Self::Udp6 => {
                        GetExtendedUdpTable(buffer, &mut bytes, 0, family, UDP_TABLE_OWNER_PID, 0)
                    }
                }
            };
            if status == 0 {
                ensure!(
                    bytes as usize <= mem::size_of_val(words.as_slice()),
                    "invalid ownership table length"
                );
                words.truncate(bytes as usize / 4);
                return Ok(words);
            }
            if status != ERROR_INSUFFICIENT_BUFFER {
                return Err(io::Error::from_raw_os_error(status as i32).into());
            }
            ensure!(
                (4..=16 << 20).contains(&bytes),
                "ownership table size out of bounds"
            );
            words.resize((bytes as usize).div_ceil(4), 0);
        }
        anyhow::bail!("endpoint table kept changing size")
    }
}

#[cfg(windows)]
pub(crate) fn rows(root: &super::Instance) -> Result<Vec<Value>> {
    let process = super::tcp::same_user_process(root.pid)?;
    let (creation, _, _) = super::times(process.0)?;
    ensure!(
        root.lifetime == format!("filetime:{creation}"),
        "target instance changed"
    );
    let mut rows = Vec::new();
    let mut unavailable = Vec::new();
    let mut omitted = 0;
    for (name, table) in [
        ("tcp4", Table::Tcp4),
        ("tcp6", Table::Tcp6),
        ("udp4", Table::Udp4),
        ("udp6", Table::Udp6),
    ] {
        match table
            .read(None)
            .and_then(|data| table.project(&data, root.pid, &mut rows))
        {
            Ok(n) => omitted += n,
            Err(error) => unavailable.push(json!({"table":name,"reason":error.to_string()})),
        }
    }
    // A live, held process handle brackets the entire read, including
    // failed tables. Never return rows collected across process exit.
    super::ensure_live(process.0)?;
    let incomplete = !unavailable.is_empty() || omitted != 0;
    rows.push(json!({"kind":"event","scope":"process",
        "name":if incomplete{"sockets_incomplete"}else{"socket_snapshot"},
        "quantity":"gauge","units":{"observed_endpoints":"endpoints","omitted_endpoints":"endpoints"},
        "observed_endpoints":rows.len(),"omitted_endpoints":omitted,
        "unavailable_tables":unavailable,
        "reason":incomplete.then_some("incomplete IP Helper endpoint tables"),
        "limits":"Binding PID at observation. Socket lifetime, shared handles, UDP peers, queues and traffic totals unknown."}));
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(n: u16) -> u32 {
        // IP Helper only defines the lower 16 bits.
        0xabcd_0000 | u32::from(n.to_be())
    }

    #[test]
    fn ipv4_matches_only_the_binding_pid_and_suppresses_listener_peers() {
        let a = u32::from_ne_bytes([127, 0, 0, 1]);
        let b = u32::from_ne_bytes([192, 0, 2, 3]);
        let mut rows = Vec::new();
        let words = [
            4,
            5,
            b,
            port(501),
            a,
            port(700),
            0,
            5,
            b,
            port(502),
            a,
            port(700),
            78,
            2,
            a,
            port(700),
            b,
            port(600),
            77,
            5,
            a,
            port(700),
            b,
            port(503),
            77,
        ];
        assert_eq!(Table::Tcp4.project(&words, 77, &mut rows).unwrap(), 0);
        Table::Udp4
            .project(&[2, b, port(3), 78, a, port(8080), 77], 77, &mut rows)
            .unwrap();
        assert_eq!(rows.len(), 3);
        assert!(
            rows.iter()
                .all(|r| r["owner_pid"] == 77 && r["local_address"] == "127.0.0.1")
        );
        assert_eq!(rows[0]["state"], "listen");
        assert!(rows[0]["remote_address"].is_null() && rows[0]["remote_port"].is_null());
        assert_eq!(rows[1]["state"], "established");
        assert_eq!(rows[1]["remote_address"], "192.0.2.3");
        assert_eq!(rows[1]["remote_port"], 503);
        assert_eq!(rows[2]["protocol"], "udp");
        assert_eq!(rows[2]["local_port"], 8080);
        assert!(rows[2]["remote_address"].is_null() && rows[2]["state"].is_null());
        assert!(
            rows.iter()
                .all(|r| r["additive"] == false && r.get("value").is_none())
        );
    }

    #[test]
    fn ipv6_scope_ids_and_ports_are_in_network_order() {
        let link = u32::from_ne_bytes([0xfe, 0x80, 0, 0]);
        let a = u32::from_ne_bytes([0, 0, 0, 1]);
        let b = u32::from_ne_bytes([0, 0, 0, 2]);
        let mut rows = Vec::new();
        Table::Tcp6
            .project(
                &[
                    1,
                    link,
                    0,
                    0,
                    a,
                    13_u32.to_be(),
                    port(1234),
                    link,
                    0,
                    0,
                    b,
                    14_u32.to_be(),
                    port(5678),
                    5,
                    123,
                ],
                123,
                &mut rows,
            )
            .unwrap();
        Table::Udp6
            .project(
                &[1, link, 0, 0, a, 13_u32.to_be(), port(9000), 123],
                123,
                &mut rows,
            )
            .unwrap();
        for r in &rows {
            assert_eq!(r["local_address"], "fe80::1");
            assert_eq!(r["local_scope_id"], 13);
        }
        assert_eq!(rows[0]["remote_address"], "fe80::2");
        assert_eq!(rows[0]["remote_scope_id"], 14);
        assert_eq!(rows[0]["remote_port"], 5678);
        assert_eq!(rows[1]["local_port"], 9000);
        assert!(rows[1]["remote_scope_id"].is_null());
    }

    #[test]
    fn reject_bad_lengths_before_projecting_and_limit_matches_per_table() {
        let mut rows = Vec::new();
        for words in [&[][..], &[u32::MAX], &[2, 0, port(1), 1], &[1, 0, port(1)]] {
            assert!(Table::Udp4.project(words, 1, &mut rows).is_err());
        }
        assert!(
            Table::Udp4
                .project(&[1, 0, port(1), 0], 0, &mut rows)
                .is_err()
        );
        assert!(rows.is_empty());
        let mut data = vec![(LIMIT + 3) as u32];
        data.extend([0, port(9), 1].repeat(LIMIT + 2));
        data.extend([0, port(10), 2]);
        assert_eq!(Table::Udp4.project(&data, 1, &mut rows).unwrap(), 2);
        assert_eq!(rows.len(), LIMIT);
    }

    #[cfg(windows)]
    #[test]
    fn stale_creation_time_cannot_select_a_reused_pid() {
        let mut instance = super::super::sample(std::process::id()).unwrap().instance;
        instance.lifetime.push('x');
        assert!(rows(&instance).is_err());
    }
}
