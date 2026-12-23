#![cfg(target_os = "linux")]
use hunin_capture::{preview, record};
use serde_json::{Value, json};

fn attach(source: &str) -> Vec<Value> {
    attach_pid(source, std::process::id())
}

fn attach_pid(source: &str, pid: u32) -> Vec<Value> {
    let plan = json!({"pid":pid,"sources":["process",source],"duration_ms":130,"interval_ms":15});
    let mut rows = Vec::new();
    let result = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |_, row| {
            rows.push(row);
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    assert!(!rows.is_empty(), "{result}");
    rows
}

#[test]
fn socket_gauges_exclude_unowned_peers_and_keep_descriptor_aliases_together() {
    use std::{
        fs,
        io::{Read, Write},
        net::{TcpListener, TcpStream, UdpSocket},
        os::fd::OwnedFd,
        process::{Command, Stdio},
        time::Duration,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut sender = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut receiver, _) = listener.accept().unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let datagrams = UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.connect(datagrams.local_addr().unwrap()).unwrap();
    udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    // The selected process shares only the two receiving sockets. Keep
    // both senders, the TCP listener and an unrelated socket outside it.
    let unrelated = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut child = Command::new("/bin/sleep")
        .arg("8")
        .stdin(Stdio::from(OwnedFd::from(receiver.try_clone().unwrap())))
        .stdout(Stdio::from(OwnedFd::from(receiver.try_clone().unwrap())))
        .stderr(Stdio::from(OwnedFd::from(udp.try_clone().unwrap())))
        .spawn()
        .unwrap();
    let pid = child.id();
    let namespace = fs::read_link(format!("/proc/{pid}/ns/net")).unwrap();
    let payload = b"never-record-test-payload";
    sender.write_all(payload).unwrap();
    datagrams
        .send_to(payload, udp.local_addr().unwrap())
        .unwrap();
    let queued = attach_pid("linux.sockets", pid);
    let mut buf = [0; 64];
    receiver.read_exact(&mut buf[..payload.len()]).unwrap();
    assert_eq!(&buf[..payload.len()], payload);
    let len = udp.recv(&mut buf).unwrap();
    assert_eq!(&buf[..len], payload);
    let drained = attach_pid("linux.sockets", pid);
    sender.write_all(&[71; 17]).unwrap();
    let reused = attach_pid("linux.sockets", pid);
    child.kill().unwrap();
    child.wait().unwrap();
    let mut tcp = None;
    let mut cookie = None;
    for (rows, bytes, has_udp) in [
        (&queued, payload.len(), true),
        (&drained, 0, false),
        (&reused, 17, false),
    ] {
        assert!(
            !serde_json::to_string(rows)
                .unwrap()
                .contains("never-record-test-payload")
        );
        let entries = rows
            .iter()
            .filter(|row| row["name"] == "socket_queue")
            .collect::<Vec<_>>();
        assert!(
            entries.iter().any(|row| row["protocol"] == "tcp"),
            "{rows:?}"
        );
        assert!(
            entries.iter().any(|row| row["protocol"] == "udp"),
            "{rows:?}"
        );
        for row in entries {
            assert_eq!(row["pid"], pid);
            assert_eq!(row["network_namespace"], json!(namespace));
            assert_eq!(row["local_address"], "127.0.0.1");
            assert_eq!(row["remote_address"], "127.0.0.1");
            assert_eq!(row["quantity"], "gauge");
            assert!(row["time_ns"].as_u64() >= row["read_start_ns"].as_u64());
            if row["protocol"] == "tcp" {
                assert_ne!(row["local_port"], unrelated.local_addr().unwrap().port());
                assert_eq!(row["fds"], json!([0, 1]));
                assert_eq!(row["local_port"], receiver.local_addr().unwrap().port());
                assert_eq!(row["remote_port"], sender.local_addr().unwrap().port());
                assert_eq!(row["state"], "established");
                assert_eq!(row["rx_sequence_bytes"], bytes);
                if let Some(info) = row.get("tcp_info") {
                    assert!(info["gauge"]["tcpi_rtt"].is_u64());
                    assert_eq!(row["units"]["tcp_info"]["gauge"]["tcpi_rtt"], "us");
                    assert!(info["cumulative"]["tcpi_total_retrans"].is_u64());
                    assert_eq!(
                        &row["socket_cookie"],
                        cookie.get_or_insert_with(|| row["socket_cookie"].clone())
                    );
                    if let Some(received) = info["cumulative"]["tcpi_bytes_received"].as_u64() {
                        let delivered = payload.len() + if bytes == 17 { 17 } else { 0 };
                        assert_eq!(received, delivered as u64);
                    }
                } else {
                    assert!(row["tcp_info_unavailable"].is_string());
                    assert!(rows.iter().any(|r| r["name"] == "sockets_incomplete"));
                }
                assert_eq!(
                    &row["inode"],
                    tcp.get_or_insert_with(|| row["inode"].clone())
                );
            } else {
                assert_eq!(row["fds"], json!([2]));
                assert_eq!(row["local_port"], udp.local_addr().unwrap().port());
                assert_eq!(row["remote_port"], datagrams.local_addr().unwrap().port());
                assert_eq!(row["rx_memory_bytes"].as_u64().unwrap() > 0, has_udp);
                assert!(row["rx_sequence_bytes"].is_null());
            }
        }
    }
    eprintln!("TCP_INFO cookie on reused local connection: {cookie:?}");
}

#[test]
fn pending_connections_are_counts_and_local_socket_pairs_stay_unresolved() {
    use std::{
        net::{TcpListener, TcpStream},
        os::{fd::OwnedFd, unix::net::UnixStream},
        process::{Command, Stdio},
    };
    let listener = TcpListener::bind("[::1]:0")
        .or_else(|_| TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let address = listener.local_addr().unwrap();
    let (local, _other) = UnixStream::pair().unwrap();
    let mut child = Command::new("/bin/sleep")
        .arg("8")
        .stdin(Stdio::from(OwnedFd::from(listener)))
        .stdout(Stdio::from(OwnedFd::from(local)))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let clients = [
        TcpStream::connect(address).unwrap(),
        TcpStream::connect(address).unwrap(),
    ];
    let rows = attach_pid("linux.sockets", child.id());
    child.kill().unwrap();
    child.wait().unwrap();
    let summary = rows.iter().find(|r| r["matched_sockets"] == 1).unwrap();
    assert_eq!(summary["unresolved_descriptors"], 1);
    let queue = rows.iter().find(|r| r["name"] == "socket_queue").unwrap();
    assert_eq!(queue["fds"], json!([0]));
    assert_eq!(queue["local_address"], address.ip().to_string());
    assert_eq!(queue["local_port"], address.port());
    assert!(queue["remote_port"].is_null());
    assert_eq!(queue["state"], "listen");
    assert_eq!(queue["accept_queue"], clients.len());
    assert_eq!(queue["units"]["accept_queue"], "connections");
    assert!(queue["rx_sequence_bytes"].is_null());
    eprintln!("verified queued accepts on {address}");
}

#[test]
fn host_totals_have_distinct_scope_and_real_process_limits() {
    let rows = attach("linux.host");
    let process = rows.iter().find(|r| r["name"] == "cpu_time").unwrap();
    let host = rows.iter().find(|r| r["name"] == "host_cpu").unwrap();
    assert_ne!(host["target"], process["target"]);
    assert!(host["pid"].is_null());
    assert_eq!(
        host["ticks_per_second"],
        process["native"]["ticks_per_second"]
    );
    assert!(host["ticks"]["user"].is_u64() && host["ticks"]["idle"].is_u64());
    assert!(host["logical_processors_online"].is_u64());
    assert_eq!(host["units"]["ticks"]["system"], "ticks");
    let visible = std::fs::read_to_string("/proc/stat").unwrap();
    let processors = host["processors"].as_object().unwrap();
    for (name, fields) in processors {
        let now = visible
            .lines()
            .find(|line| line.split_ascii_whitespace().next() == Some(name))
            .unwrap();
        let user = now
            .split_ascii_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u64>()
            .unwrap();
        assert!(fields["user"].as_u64().unwrap() <= user);
        assert_eq!(host["units"]["processors"][name]["user"], "ticks");
    }
    assert!(!processors.is_empty());
    let limits = rows.iter().find(|r| r["name"] == "process_limits").unwrap();
    assert_eq!(limits["target"], process["target"]);
    assert_eq!(limits["pid_namespace"], limits["observer_pid_namespace"]);
    assert!(limits["leader_allowed_cpus"].is_string());
    let mut raw = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut raw) }, 0);
    assert_eq!(
        limits["limits"]["Max open files"]["soft"], raw.rlim_cur,
        "{limits}"
    );
}

#[test]
fn writer_then_blocked_pipe_reader_keeps_io_totals_and_wait_evidence_separate() {
    use std::{
        fs::File,
        io::{Read, Write},
        os::fd::{AsRawFd, FromRawFd},
        sync::mpsc,
        thread,
    };
    let mut ends = [-1; 2];
    assert_eq!(
        unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) },
        0
    );
    let [mut read, mut write] = ends.map(|fd| unsafe { File::from_raw_fd(fd) });
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as u32;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&[17u8; 65536]).unwrap();
        file.as_file().sync_data().unwrap();
        tx.send((tid, file.as_raw_fd(), file.path().to_owned()))
            .unwrap();
        let mut byte = [0; 1];
        read.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [99]);
    });
    let (tid, fd, path) = rx.recv().unwrap();
    let rows = attach("linux.io");
    write.write_all(&[99]).unwrap();
    worker.join().unwrap();
    let blocked = rows
        .iter()
        .find(|r| r["name"] == "thread_io" && r["tid"] == tid && r["state_after"] == "S")
        .unwrap();
    assert!(
        blocked["io"]["wchar"].as_u64().is_some_and(|n| n >= 65536),
        "{blocked}"
    );
    assert!(blocked["voluntary_switches"].is_u64());
    assert!(blocked["duration_ns"].is_null());
    let call = &blocked["syscall"];
    if !call["unavailable"].is_null() {
        eprintln!("syscall hidden: {}", call["unavailable"]);
    } else {
        assert_eq!(call["name"], "read", "{blocked}");
        assert_eq!(call["fd"], ends[0]);
        assert_eq!(call["requested_bytes"], 1);
        assert!(
            call["descriptor_at_read"]["path"]
                .as_str()
                .is_some_and(|p| p.starts_with("pipe:["))
        );
        eprintln!(
            "verified sampled read, state S, wchan {}",
            blocked["wait_channel"]
        );
    }
    let entry = rows
        .iter()
        .filter_map(|r| r["descriptors"].as_array())
        .flatten()
        .find(|d| d["fd"] == fd && d["path"] == json!(path))
        .unwrap();
    assert_eq!(entry["position"], 65536);
    assert!(entry["inode"].is_u64());
}

#[test]
fn late_observers_rejoin_with_fresh_image_membership_and_generation() {
    use std::{cell::Cell, process::Command};
    // Use a small independent image. Symbolizing this test executable can
    // itself take seconds in an unoptimized build.
    let mut child = Command::new("/bin/sleep").arg("10").spawn().unwrap();
    let plan = json!({"pid":child.id(),"interval_ms":30,"duration_ms":5000});
    let mut events = Vec::new();
    let step = Cell::new(0usize);
    let ready = Cell::new(false);
    let result = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |id, row| {
            // Require an actual published observation before the next
            // transition. A removal only publishes a control receipt.
            if id == "process" && step.get() == 0
                || id == "@control" && row["action"] == "remove_source"
                || row["source_generation"] == format!("ctl-{}", step.get())
            {
                ready.set(true);
            }
            events.push((id.to_owned(), row));
            Ok(())
        },
        &mut || {
            if !ready.replace(false) {
                return Ok(None);
            }
            let changes = [
                ("add_source", "linux.images"),
                ("remove_source", "linux.images"),
                ("add_source", "linux.images"),
                ("add_source", "linux.io"),
                ("add_source", "linux.host"),
                ("add_source", "linux.sockets"),
            ];
            let Some((action, source)) = changes.get(step.get()) else {
                return Ok(Some("stop".into()));
            };
            step.set(step.get() + 1);
            Ok(Some(
                json!({"id":format!("ctl-{}",step.get()),"source":source,"action":action})
                    .to_string(),
            ))
        },
    );
    child.kill().unwrap();
    child.wait().unwrap();
    let result = result.unwrap();
    assert_eq!(result["execution"]["stop_reason"], "stop", "{result}");
    let controls: Vec<_> = events.iter().filter(|(id, _)| id == "@control").collect();
    assert_eq!(controls.len(), 6, "{result}");
    assert!(
        controls.iter().all(|(_, r)| r["status"] == "applied"),
        "{controls:?}"
    );
    for (id, generation) in [
        ("linux.images", "ctl-1"),
        ("linux.images", "ctl-3"),
        ("linux.io", "ctl-4"),
        ("linux.host", "ctl-5"),
        ("linux.sockets", "ctl-6"),
    ] {
        assert!(
            events
                .iter()
                .any(|(source, row)| source == id && row["source_generation"] == generation),
            "{id} {generation}"
        );
    }
}
