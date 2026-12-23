// /proc/PID/net covers a namespace. Never project a table entry before
// matching its inode to a socket in the selected leader's descriptor table.
use super::*;
mod diag;
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read},
    net::IpAddr,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
};

#[derive(Default)]
struct Socket {
    fds: Vec<u32>,
    observation: Option<Value>,
    ambiguous: bool,
}

fn endpoint(text: &str, v6: bool) -> Result<(IpAddr, u16)> {
    let (addr, port) = text.split_once(':').context("missing socket port")?;
    ensure!(
        addr.is_ascii() && addr.len() == if v6 { 32 } else { 8 } && port.len() == 4,
        "invalid socket address"
    );
    // procfs prints one native-endian word for IPv4 and four for IPv6.
    let mut bytes = [0; 16];
    for i in (0..addr.len()).step_by(8) {
        let word = u32::from_str_radix(&addr[i..i + 8], 16)?;
        bytes[i / 2..i / 2 + 4].copy_from_slice(&word.to_ne_bytes());
    }
    let ip = if v6 {
        IpAddr::from(bytes)
    } else {
        IpAddr::from(<[u8; 4]>::try_from(&bytes[..4])?)
    };
    Ok((ip, u16::from_str_radix(port, 16)?))
}

fn decode(table: &str, fields: &[&str; 10]) -> Result<Value> {
    let v6 = table.ends_with('6');
    let tcp = table.starts_with("tcp");
    let (local, port) = endpoint(fields[1], v6)?;
    let (remote, peer) = endpoint(fields[2], v6)?;
    let associated = !remote.is_unspecified() || peer != 0;
    let state = u8::from_str_radix(fields[3], 16)?;
    let (tx, rx) = fields[4].split_once(':').context("missing queue")?;
    let tx = u32::from_str_radix(tx, 16)?;
    let rx = u32::from_str_radix(rx, 16)?;
    let mut row = json!({"kind":"event","name":"socket_queue","scope":"socket","quantity":"gauge",
        "protocol":if tcp {"tcp"}else{"udp"},"family":if v6 {"ipv6"}else{"ipv4"},"state_code":state,
        "local_address":local,"local_port":port,
        "remote_address":associated.then_some(remote),"remote_port":associated.then_some(peer)});
    if tcp && state == 10 {
        // A listening socket reports sk_ack_backlog in the receive column.
        row["state"] = json!("listen");
        row["accept_queue"] = json!(rx);
        row["units"] = json!({"accept_queue":"connections"});
    } else if tcp {
        row["state"] = json!(match state {
            1 => "established",
            2 => "syn_sent",
            3 => "syn_received",
            4 => "fin_wait_1",
            5 => "fin_wait_2",
            6 => "time_wait",
            7 => "close",
            8 => "close_wait",
            9 => "last_ack",
            11 => "closing",
            _ => "unknown",
        });
        row["tx_sequence_bytes"] = json!(tx);
        row["rx_sequence_bytes"] = json!(rx);
        row["unrecovered_rto"] = json!(u32::from_str_radix(fields[6], 16)?);
        row["units"] = json!({"tx_sequence_bytes":"bytes","rx_sequence_bytes":"bytes","unrecovered_rto":"count"});
    } else {
        row["tx_memory_bytes"] = json!(tx);
        row["rx_memory_bytes"] = json!(rx);
        row["units"] = json!({"tx_memory_bytes":"bytes","rx_memory_bytes":"bytes"});
    }
    Ok(row)
}

fn read_table(name: &str, input: impl Read, sockets: &mut BTreeMap<u64, Socket>) -> Result<()> {
    const BUDGET: u64 = 4 << 20;
    let mut source = BufReader::new(input.take(BUDGET));
    let mut line = String::new();
    source.read_line(&mut line)?;
    ensure!(
        line.contains("local_address") && line.contains("inode"),
        "invalid socket header"
    );
    loop {
        line.clear();
        if source.read_line(&mut line)? == 0 {
            break;
        }
        ensure!(line.ends_with('\n'), "short socket row");
        let mut fields = [""; 10];
        for (dst, item) in fields.iter_mut().zip(line.split_ascii_whitespace()) {
            *dst = item;
        }
        let inode = fields[9].parse::<u64>()?;
        if let Some(socket) = sockets.get_mut(&inode) {
            if socket.observation.is_some() {
                socket.ambiguous = true;
            } else {
                socket.observation = Some(decode(name, &fields)?);
            }
        }
    }
    ensure!(source.get_ref().limit() > 0, "socket table byte limit");
    Ok(())
}

fn inode(path: &Path) -> Result<Option<u64>> {
    let link = fs::read_link(path)?;
    let Some(number) = link
        .to_str()
        .and_then(|s| s.strip_prefix("socket:["))
        .and_then(|s| s.strip_suffix(']'))
    else {
        return Ok(None);
    };
    let inode = number.parse::<u64>()?;
    let meta = fs::metadata(path)?;
    ensure!(
        inode != 0 && meta.file_type().is_socket() && meta.ino() == inode,
        "socket changed"
    );
    Ok(Some(inode))
}

pub(crate) fn rows(root: &Instance) -> Result<Vec<Value>> {
    let pid = root.pid;
    let first = sample(pid)?.instance;
    root.verify(&first)?;
    let path = PathBuf::from(format!("/proc/{pid}"));
    let namespace = fs::read_link(path.join("ns/net"))?;
    let directory = path.join("fd");
    let mut sockets = BTreeMap::<u64, Socket>::new();
    let mut skipped = 0;
    let mut truncated = false;
    for (i, entry) in fs::read_dir(&directory)?.enumerate() {
        if i >= 256 {
            truncated = true;
            break;
        }
        let entry = entry?;
        let fd = entry
            .file_name()
            .to_str()
            .context("invalid descriptor")?
            .parse()?;
        match inode(&entry.path()) {
            Ok(Some(number)) => sockets.entry(number).or_default().fds.push(fd),
            Err(_) => skipped += 1,
            Ok(None) => {}
        }
    }
    let mut unavailable = Vec::new();
    if !sockets.is_empty() {
        for table in ["tcp", "tcp6", "udp", "udp6"] {
            let input = fs::File::open(path.join("net").join(table));
            let result = input
                .map_err(anyhow::Error::from)
                .and_then(|file| read_table(table, file, &mut sockets));
            if let Err(e) = result {
                unavailable.push(json!({"table":table,"reason":e.to_string()}));
            }
        }
    }
    let mut rows = Vec::new();
    let mut unresolved = 0;
    let same_net = fs::read_link("/proc/self/ns/net").is_ok_and(|observer| observer == namespace);
    let mut missing_info = 0;
    for (number, mut socket) in sockets {
        if !socket.ambiguous
            && let Some(row) = socket.observation.as_mut()
            && row["protocol"] == "tcp"
            && row["state"] == "established"
        {
            let info = if same_net {
                diag::read(row, number)
            } else {
                Err(anyhow::anyhow!(
                    "different or unknown observer network namespace"
                ))
            };
            match info {
                Ok(mut data) => {
                    if let Some(cookie) = data.as_object_mut().unwrap().remove("socket_cookie") {
                        row["socket_cookie"] = cookie;
                    }
                    row["units"]["tcp_info"] =
                        data.as_object_mut().unwrap().remove("units").unwrap();
                    row["tcp_info"] = data;
                }
                Err(e) => {
                    missing_info += 1;
                    row["tcp_info_unavailable"] = json!(e.to_string());
                }
            }
        }
        let checked = socket.fds.len();
        socket
            .fds
            .retain(|fd| inode(&directory.join(fd.to_string())).is_ok_and(|i| i == Some(number)));
        skipped += checked - socket.fds.len();
        if socket.ambiguous {
            skipped += socket.fds.len();
            continue;
        }
        let Some(mut row) = socket.observation else {
            unresolved += socket.fds.len();
            continue;
        };
        if !socket.fds.is_empty() {
            socket.fds.sort_unstable();
            row["fds"] = json!(socket.fds);
            row["inode"] = json!(number);
            row["network_namespace"] = json!(namespace);
            rows.push(row);
        }
    }
    ensure!(
        namespace == fs::read_link(path.join("ns/net"))?,
        "network namespace changed"
    );
    let last = sample(pid)?.instance;
    first.verify(&last)?;
    ensure!(
        first.image_id == last.image_id && first.image == last.image,
        "image changed during socket read"
    );
    let incomplete = skipped != 0 || truncated || !unavailable.is_empty() || missing_info != 0;
    rows.push(json!({"kind":"event","name":if incomplete {"sockets_incomplete"}else{"socket_snapshot"},
        "quantity":"gauge","units":{"matched_sockets":"sockets","unresolved_descriptors":"descriptors",
            "changed_or_unreadable_descriptors":"descriptors"},
        "scope":"leader_thread","network_namespace":namespace,"matched_sockets":rows.len(),
        "unresolved_descriptors":unresolved,"changed_or_unreadable_descriptors":skipped,
        "descriptor_limit_exceeded":truncated,"unavailable_tables":unavailable,
        "tcp_info_unavailable":missing_info,
        "reason":incomplete.then_some("descriptor, network table or TCP_INFO coverage incomplete"),
        "limits":"Point observations only. Other protocols, unbound sockets and other namespaces may be unresolved. Application attribution, continuous lifetime and wire traffic unknown."}));
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_table_ignores_unrelated_rows_and_withholds_ambiguous_inodes() {
        let address = format!("{:08X}", u32::from_ne_bytes([127, 0, 0, 1]));
        let input = format!(
            "sl local_address inode\n0: unrelated remote 01 0 0 0 0 0 43\n1: {address}:C001 00000000:0000 0A 00000000:00000002 00:00 0 0 0 42\n"
        );
        let mut selected = BTreeMap::from([(42, Socket::default())]);
        read_table("tcp", input.as_bytes(), &mut selected).unwrap();
        let row = selected[&42].observation.as_ref().unwrap();
        assert_eq!(row["local_address"], "127.0.0.1");
        assert_eq!(row["local_port"], 49153);
        assert!(row["remote_address"].is_null());
        assert_eq!(row["accept_queue"], 2);
        assert!(row["rx_sequence_bytes"].is_null());
        assert!(!selected[&42].ambiguous);
        read_table("tcp", input.as_bytes(), &mut selected).unwrap();
        assert!(selected[&42].ambiguous);
        assert!(!selected.contains_key(&43));
    }

    #[test]
    fn ipv6_word_order_and_truncated_socket_rows() {
        let address = format!("{:024}{:08X}:1234", 0, u32::from_ne_bytes([0, 0, 0, 1]));
        assert_eq!(
            endpoint(&address, true).unwrap(),
            ("::1".parse().unwrap(), 0x1234)
        );
        assert!(endpoint(&address, false).is_err());
        assert!(
            read_table(
                "udp6",
                b"local_address inode\nshort".as_slice(),
                &mut BTreeMap::new()
            )
            .is_err()
        );
    }

    #[test]
    fn changed_target_lifetime_yields_no_socket_rows() {
        let mut target = sample(std::process::id()).unwrap().instance;
        target.lifetime.push('x');
        assert!(rows(&target).is_err());
    }
}
