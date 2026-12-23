//! One PID-filtered nettop snapshot. The process totals and endpoint rows
//! overlap. A second snapshot need not describe the same socket population.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const COLUMNS: &str = "time,interface,state,bytes_in,bytes_out,rx_dupe,rx_ooo,re-tx,rtt_min,rtt_avg,rtt_var,rcvsize,tx_win,cc_algo";
pub const MAX_BYTES: usize = 1 << 20;

pub fn snapshot(bytes: &[u8], pid: u32) -> Result<Vec<Value>> {
    ensure!(
        bytes.len() <= MAX_BYTES && bytes.ends_with(b"\n"),
        "invalid nettop report size or termination"
    );
    let mut csv = csv::Reader::from_reader(bytes);
    let header = csv.headers()?.clone();
    let columns: BTreeSet<_> = header.iter().filter(|s| !s.is_empty()).collect();
    ensure!(
        header.get(0) == Some("time")
            && header.get(1) == Some("")
            && header.iter().next_back() == Some("")
            && columns.len() + 2 == header.len()
            && ["bytes_in", "bytes_out", "state", "interface"]
                .iter()
                .all(|k| columns.contains(k)),
        "unexpected nettop header"
    );
    let mut rows = Vec::new();
    let mut connections = 0;
    let wanted = pid.to_string();
    for (index, result) in csv.records().enumerate() {
        let record = result?;
        let label = &record[1];
        ensure!(
            record.iter().next_back() == Some("") && !record[0].is_empty(),
            "invalid nettop row"
        );
        let mut row =
            json!({"kind":"event","provider":"nettop","quantity":"gauge","record_index":index});
        if index == 0 {
            ensure!(
                !label.contains("<->")
                    && label
                        .rsplit_once('.')
                        .is_some_and(|(_, suffix)| suffix == wanted),
                "missing nettop summary for selected process"
            );
            row["scope"] = json!("process");
            row["name"] = json!("process_traffic");
            row["definition"] = json!(
                "nettop summary over reported sockets. population can change and counts can predate collection"
            );
        } else {
            let (prefix, pair) = label.split_once(' ').context("unexpected nettop process")?;
            ensure!(
                matches!(prefix, "tcp4" | "tcp6" | "udp4" | "udp6"),
                "unknown nettop endpoint"
            );
            let (local, remote) = pair.split_once("<->").context("missing nettop peer")?;
            ensure!(
                !local.is_empty() && !remote.is_empty(),
                "empty nettop address"
            );
            connections += 1;
            if connections > 256 {
                continue;
            }
            row["scope"] = json!("socket");
            row["name"] = json!("connection_traffic");
            row["definition"] = json!(
                "reported transport counts at read time. endpoint reuse can hide a change of socket"
            );
            row["protocol"] = json!(&prefix[..3]);
            row["family"] = json!(if prefix.ends_with('4') {
                "ipv4"
            } else {
                "ipv6"
            });
            row["endpoint"] = json!(label);
            row["local_endpoint"] = json!(local);
            if !matches!(remote, "*:*" | "*.*") {
                row["remote_endpoint"] = json!(remote);
            }
        }
        let native: BTreeMap<_, _> = header
            .iter()
            .zip(record.iter())
            .filter(|(k, _)| !k.is_empty())
            .collect();
        for (k, v) in &native {
            if v.is_empty() {
                continue;
            }
            match *k {
                "bytes_in" | "bytes_out" => {
                    row[k] = json!(v.parse::<u64>().context("invalid nettop byte count")?);
                    row["units"][k] = json!("bytes");
                }
                "interface" | "state" | "cc_algo" => row[k] = json!(v),
                "rtt_min" | "rtt_avg" | "rtt_var" => {
                    if let Some(number) = v.strip_suffix(" ms").and_then(|s| s.parse::<f64>().ok())
                        && number.is_finite()
                        && number >= 0.0
                    {
                        row[k] = json!(number);
                        row["units"][k] = json!("ms");
                    }
                }
                _ => {}
            }
        }
        row["native"] = json!(native);
        row["native"]["label"] = json!(label);
        rows.push(row);
    }
    let truncated = connections > 256;
    rows.push(json!({"kind":"event","provider":"nettop","scope":"process","quantity":"gauge",
        "name":if truncated{"sockets_incomplete"}else{"socket_snapshot"},
        "reason":truncated.then_some("nettop connection limit reached"),
        "process_summary":!rows.is_empty(),"reported_connections":connections,
        "units":{"reported_connections":"connections"},
        "limits":"overlapping process and connection observations. missing rows cannot establish zero traffic. socket lifetime, application operations and wire totals unknown"}));
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    const HEADER: &str = "time,,interface,state,bytes_in,bytes_out,rtt_avg,re-tx,\n";
    const SUMMARY: &str = "13:30:01.014552,app.server.777,,,42,5,,1,\n";
    const TCP: &str =
        "13:30:01.014551,tcp6 ::1.51313<->::1.51314,lo0,Established,42,5,1.50 ms,1,\n";
    const LISTEN: &str = "13:30:01.014550,tcp6 ::1.51313<->*.*,lo0,Listen,,,,,\n";
    #[test]
    fn scoped_counts_preserve_native_rtt_and_missing_values() {
        let report = [HEADER, SUMMARY, TCP, LISTEN].concat();
        let rows = snapshot(report.as_bytes(), 777).unwrap();
        assert_eq!(rows[0]["name"], "process_traffic");
        assert_eq!(rows[0]["bytes_out"], 5);
        assert_eq!(rows[1]["native"]["re-tx"], "1");
        assert_eq!(rows[1]["native"]["rtt_avg"], "1.50 ms");
        assert_eq!(rows[1]["rtt_avg"], 1.5);
        assert_eq!(rows[1]["units"]["rtt_avg"], "ms");
        assert_eq!(rows[1]["local_endpoint"], "::1.51313");
        assert!(rows[2].get("bytes_in").is_none());
        assert!(rows[2].get("remote_endpoint").is_none());
        assert_eq!(rows[3]["reported_connections"], 2);
        let empty = snapshot(HEADER.as_bytes(), 777).unwrap();
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0]["process_summary"], false);
        assert!(empty[0].get("bytes_in").is_none());
    }
    #[test]
    fn never_mix_processes_or_claim_full_coverage_on_truncation() {
        let full = format!("{HEADER}{SUMMARY}{}", TCP.repeat(257));
        let rows = snapshot(full.as_bytes(), 777).unwrap();
        assert_eq!(rows.len(), 258);
        assert_eq!(rows.last().unwrap()["name"], "sockets_incomplete");
        assert!(snapshot(full.as_bytes(), 778).is_err());
        assert!(snapshot(format!("{full}{SUMMARY}").as_bytes(), 777).is_err());
        assert!(snapshot(format!("{HEADER}{TCP}").as_bytes(), 777).is_err());
        assert!(snapshot(format!("{HEADER}{TCP}").as_bytes(), 51314).is_err());
        assert!(snapshot(full.trim_end().as_bytes(), 777).is_err());
        assert!(snapshot(full.replacen("bytes_in", "bytes_out", 1).as_bytes(), 777).is_err());
    }
}
