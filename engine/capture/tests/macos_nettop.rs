#![cfg(target_os = "macos")]

use hunin_capture::{preview, record};
use serde_json::json;
use std::{cell::Cell, net::UdpSocket, time::Duration};

#[test]
fn late_join_reads_udp_traffic_without_consuming_it() {
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    sender.connect(receiver.local_addr().unwrap()).unwrap();
    let peer = sender.local_addr().unwrap().to_string();
    let local = receiver.local_addr().unwrap().to_string();
    let pid = std::process::id();
    let plan = json!({"pid":pid,"duration_ms":1500,"interval_ms":70,"sources":["process"]});
    let transition = Cell::new(0);
    let mut delivered = false;
    let mut removed = false;
    let payload = b"late observer UDP control";
    record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |id, row| {
            if id == "process" && transition.get() == 0 {
                assert_eq!(sender.send(payload)?, payload.len());
                transition.set(1);
            }
            if id == "@control" {
                assert_eq!(row["status"], "applied", "{row}");
                if row["action"] == "remove_source" {
                    removed = true;
                    transition.set(5);
                }
            }
            if id == "macos.nettop" {
                assert!(!removed);
                assert_eq!(row["source_generation"], "late");
                assert_eq!(row["pid"], pid);
                if row["protocol"] == "udp" && row["local_endpoint"] == peer {
                    assert_eq!(row["remote_endpoint"], local);
                    assert_eq!(row["bytes_out"], payload.len());
                    assert!(row.get("rtt_avg").is_none());
                    delivered = true;
                    transition.set(3);
                }
            }
            Ok(())
        },
        &mut || {
            Ok(match transition.get() {
                1 => {
                    transition.set(2);
                    Some(
                        json!({"action":"add_source","id":"late","source":"macos.nettop"})
                            .to_string(),
                    )
                }
                3 => {
                    transition.set(4);
                    Some(
                        json!({"action":"remove_source","id":"done","source":"macos.nettop"})
                            .to_string(),
                    )
                }
                5 => Some("stop".to_owned()),
                _ => None,
            })
        },
    )
    .unwrap();
    assert!(delivered && removed);
    let mut buf = [0; 64];
    let got = receiver.recv(&mut buf).unwrap();
    assert_eq!(&buf[..got], payload);
}
