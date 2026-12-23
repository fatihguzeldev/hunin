use super::events::{Header, wide, word};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, Ipv6Addr},
};

pub(super) const DISK: u128 = 0x3d6fa8d4_fe05_11d0_9dda_00c04fd7ba7c;
pub(super) const FILE: u128 = 0x90cbdc39_4a3e_11d1_84f4_0000f80464e3;
pub(super) const TCP: u128 = 0x9a280ac0_c8e0_11d1_84e2_00c04fb998a2;
pub(super) const UDP: u128 = 0xbf3a50c5_a9c9_4988_a005_2df0b7c80f80;

pub(super) fn decode(h: &Header, data: &[u8]) -> Result<Option<Value>> {
    let w = h.width;
    let d = |offset| word(data, offset, 4);
    let p = |offset| word(data, offset, w);
    let text = |offset| wide(data.get(offset..).context("truncated file name")?);
    let op = h.opcode;
    let mut row = match (h.provider, h.version, op) {
        (DISK, 2..=3, 10..=15) => {
            let mut row = json!({"kind":"windows.etw.disk","scope":"disk","name":match op {10|12=>"read",11|13=>"write",_=>"flush"}});
            let tid_offset = if matches!(op, 12 | 13 | 15) {
                row["phase"] = json!("init");
                row["irp"] = json!(p(0)?);
                w
            } else {
                row["phase"] = json!("complete");
                row["disk_number"] = json!(d(0)?);
                row["irp_flags"] = json!(d(4)?);
                if op == 14 {
                    row["response_qpc"] = json!(word(data, 8, 8)?);
                    row["irp"] = json!(p(16)?);
                    16 + w
                } else {
                    row["transfer_bytes"] = json!(d(8)?);
                    row["offset"] = json!(word(data, 16, 8)? as i64);
                    row["file_object"] = json!(p(24)?);
                    row["irp"] = json!(p(24 + w)?);
                    row["response_qpc"] = json!(word(data, 24 + 2 * w, 8)?);
                    row["units"] = json!({"transfer_bytes":"bytes","offset":"bytes"});
                    32 + 2 * w
                }
            };
            if h.version >= 3 || data.len() > tid_offset {
                row["tid"] = json!(d(tid_offset)?)
            }
            row
        }
        (FILE, 2..=3, 0 | 32 | 35 | 36) => {
            json!({"kind":"windows.etw.file","scope":"file","name":match op{0=>"name",32=>"create_name",35=>"delete_name",_=>"rundown"},"file_object":p(0)?,"path":text(w)?})
        }
        (FILE, 2..=3, 76) => {
            json!({"kind":"windows.etw.file","scope":"file","name":"operation_end","phase":"complete",
                "irp":p(0)?,"extra_info":p(w)?,"nt_status":d(2*w)?})
        }
        (FILE, 2..=3, 64..=68 | 73) => {
            // In v3 the 32-bit thread id moved after the file pointers.
            let offset = if matches!(op, 67 | 68) { 8 } else { 0 };
            let object = offset + if h.version == 2 { 2 * w } else { w };
            let tail = object + if op == 64 { w } else { 2 * w };
            let (tid, fields) = if h.version == 2 {
                (offset + w, tail)
            } else {
                (tail, tail + 4)
            };
            let mut row = json!({"kind":"windows.etw.file","scope":"file","phase":"init",
                "name":match op{64=>"create",65=>"cleanup",66=>"close",67=>"read",68=>"write",_=>"flush"},
                "irp":p(offset)?,"tid":d(tid)?,"file_object":p(object)?});
            if op == 64 {
                row["create_options"] = json!(d(fields)?);
                row["attributes"] = json!(d(fields + 4)?);
                row["share_access"] = json!(d(fields + 8)?);
                row["path"] = json!(text(fields + 12)?);
            } else {
                row["file_key"] = json!(p(object + w)?);
                if offset != 0 {
                    row["offset"] = json!(word(data, 0, 8)? as i64);
                    row["requested_bytes"] = json!(d(fields)?);
                    row["io_flags"] = json!(d(fields + 4)?);
                    row["units"] = json!({"requested_bytes":"bytes","offset":"bytes"});
                }
            }
            row
        }
        (TCP, 2, 10..=16 | 18 | 26..=32 | 34) | (UDP, 2, 10 | 11 | 26 | 27) => network(h, data)?,
        _ => return Ok(None),
    };
    if row.get("response_qpc").is_some() {
        row["units"]["response_qpc"] = json!("QPC ticks");
    }
    Ok(Some(row))
}

fn network(h: &Header, data: &[u8]) -> Result<Value> {
    let tcp = h.provider == TCP;
    let ipv6 = h.opcode >= 26;
    let action = if ipv6 { h.opcode - 16 } else { h.opcode };
    let ports = if ipv6 { 40 } else { 16 };
    ensure!(data.len() >= ports + 4, "truncated IP endpoints");
    let (destination, source) = if ipv6 {
        (
            Ipv6Addr::from(<[u8; 16]>::try_from(&data[8..24])?).to_string(),
            Ipv6Addr::from(<[u8; 16]>::try_from(&data[24..40])?).to_string(),
        )
    } else {
        (
            Ipv4Addr::from(<[u8; 4]>::try_from(&data[8..12])?).to_string(),
            Ipv4Addr::from(<[u8; 4]>::try_from(&data[12..16])?).to_string(),
        )
    };
    let d = |offset| word(data, offset, 4);
    let port = |i: usize| u16::from_be_bytes([data[i], data[i + 1]]);
    let mut row = json!({"kind":"windows.etw.network","scope":"transport","pid":d(0)?,
        "name":match action{10=>"send",11=>"receive",12=>"connect",13=>"disconnect",14=>"retransmit",15=>"accept",16=>"reconnect",_=>"copy"},
        "protocol":if tcp{"TCP"}else{"UDP"},"family":if ipv6{"IPv6"}else{"IPv4"},
        "destination":destination,"source_address":source,"destination_port":port(ports),"source_port":port(ports+2),
        "reported_bytes":d(4)?,"units":{"reported_bytes":"bytes"}});
    let mut position = ports + 4;
    if tcp && action == 10 {
        row["startime"] = json!(d(position)?);
        row["endtime"] = json!(d(position + 4)?);
        position += 8;
    } else if matches!(action, 12 | 15) {
        row["mss"] = json!(u16::from_le_bytes(
            data.get(position..position + 2)
                .context("missing TCP MSS")?
                .try_into()?
        ));
        row["receive_window"] = json!(d(position + 8)?);
        position += 16;
    }
    if tcp || data.len() > position {
        row["seqnum"] = json!(d(position)?);
        let size = data
            .len()
            .checked_sub(position + 4)
            .context("short IP record")?;
        ensure!(size == 4 || size == h.width, "invalid connection id size");
        row["connid"] = json!(word(data, position + 4, size)?);
    }
    Ok(row)
}

#[derive(Default)]
pub(super) struct Operations {
    disk: BTreeMap<u64, Option<usize>>,
    file: BTreeMap<u64, Option<usize>>,
    files: BTreeMap<u64, usize>,
    connections: BTreeMap<(u64, u64), (u64, Option<usize>)>,
}

fn same_connection(open: &Value, event: &Value) -> bool {
    let endpoints = |src: &str, sport: &str, dst: &str, dport: &str| {
        open["source_address"] == event[src]
            && open["source_port"] == event[sport]
            && open["destination"] == event[dst]
            && open["destination_port"] == event[dport]
    };
    open["family"] == event["family"]
        && (endpoints(
            "source_address",
            "source_port",
            "destination",
            "destination_port",
        ) || endpoints(
            "destination",
            "destination_port",
            "source_address",
            "source_port",
        ))
}

impl Operations {
    pub fn link(&mut self, rows: &[Value], i: usize, row: &mut Value, frequency: u64) {
        let t = row["qpc"].as_u64().unwrap();
        if row["scope"] == "transport" {
            if row["protocol"] == "TCP"
                && let (Some(id), Some(owner)) = (
                    row["connid"].as_u64().filter(|&id| id != 0),
                    row["process_record"].as_u64(),
                )
            {
                let key = (owner, id);
                if matches!(
                    row["name"].as_str(),
                    Some("connect" | "accept" | "reconnect")
                ) {
                    let tied = self
                        .connections
                        .get(&key)
                        .is_some_and(|(time, _)| *time == t);
                    self.connections.insert(key, (t, (!tied).then_some(i)));
                    if tied {
                        row["connection_uncertain"] = json!("ambiguous connection boundary");
                    }
                } else {
                    if let Some(&(start, Some(connection))) = self.connections.get(&key) {
                        if !same_connection(&rows[connection], row) {
                            self.connections.insert(key, (t, None));
                            row["connection_uncertain"] = json!("connection endpoints changed");
                        } else if start < t {
                            row["connection_record"] = json!(connection);
                        }
                    }
                    if row["name"] == "disconnect" {
                        self.connections.insert(key, (t, None));
                    }
                }
            }
            return;
        }
        if row["scope"] == "file"
            && let Some(file) = row["file_object"].as_u64().filter(|&id| id != 0)
        {
            if row["name"] == "create" {
                self.files.insert(file, i);
            } else if let Some(&opened) = self.files.get(&file) {
                if rows[opened]["qpc"] != t {
                    row["create_record"] = json!(opened)
                }
                if row["name"] == "close" || row["name"] == "delete_name" {
                    self.files.remove(&file);
                }
            }
        }
        let Some(irp) = row["irp"].as_u64().filter(|&id| id != 0) else {
            return;
        };
        let disk = row["scope"] == "disk";
        let pending = if disk { &mut self.disk } else { &mut self.file };
        if row["phase"] == "init" {
            pending
                .entry(irp)
                .and_modify(|prior| *prior = None)
                .or_insert(Some(i));
        } else if let Some(Some(index)) = pending.remove(&irp) {
            let start = &rows[index];
            let before = start["qpc"].as_u64().unwrap();
            if before < t
                && (!disk || start["name"] == row["name"])
                && (row["tid"].is_null() || start["tid"].is_null() || row["tid"] == start["tid"])
            {
                row["init_record"] = json!(index);
                row["elapsed_ns"] = json!(super::trace::ns(t - before, frequency));
                row["submitter"] = start["target"].clone();
                row["submitter_thread"] = start["worker"].clone();
            }
        }
    }
}
