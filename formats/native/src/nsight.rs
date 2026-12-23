//! Offline NVIDIA exports. No device access, replay or implicit conversion.
//! Supported layouts are ncu --csv --page raw and nsys stats cuda_gpu_trace
//! in CSV with nanosecond columns. Reject summaries and incompatible layouts.
use anyhow::{Context, Result, ensure};
use csv::{Reader, StringRecord};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn open(input: &[u8]) -> Result<(Reader<&[u8]>, StringRecord)> {
    ensure!(input.len() <= 32 * 1024 * 1024, "Nsight CSV exceeds 32 MiB");
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::Headers)
        .from_reader(input);
    let header = reader.headers()?.clone();
    ensure!(
        (1..=32768).contains(&header.len()),
        "invalid CSV column count"
    );
    let mut seen = BTreeSet::new();
    for key in &header {
        ensure!(
            !key.is_empty() && key.len() <= 4096 && seen.insert(key),
            "invalid or duplicate CSV column {key}"
        );
    }
    Ok((reader, header))
}

fn machine_number(raw: &str) -> Value {
    let raw = raw.trim();
    if let Ok(n) = raw.parse::<u64>() {
        return json!(n);
    }
    if let Ok(n) = raw.parse::<i64>() {
        return json!(n);
    }
    if raw.contains(['.', 'e', 'E'])
        && let Ok(n) = raw.parse::<f64>()
        && n.is_finite()
    {
        return json!(n);
    }
    Value::Null
}

fn push(rows: &mut Vec<Value>, row: Value, remaining: &mut usize) -> Result<()> {
    *remaining = remaining
        .checked_sub(serde_json::to_vec(&row)?.len() + 1)
        .context("CSV projection exceeds 96 MiB, narrow the export")?;
    ensure!(rows.len() < 500_000, "CSV projection exceeds row limit");
    rows.push(row);
    Ok(())
}

fn record<'a>(
    header: &'a StringRecord,
    row: &'a StringRecord,
) -> Result<BTreeMap<&'a str, &'a str>> {
    ensure!(
        row.as_slice().len() <= 4 * 1024 * 1024
            && row.iter().all(|s| s.len() <= 65536 && !s.contains('\0')),
        "invalid or oversized CSV row"
    );
    Ok(header.iter().zip(row.iter()).collect())
}

pub fn ncu(input: &[u8]) -> Result<Vec<Value>> {
    let (mut reader, header) = open(input)?;
    let mut records = reader.records();
    let units = records.next().context("missing metric unit row")??;
    let labels = record(&header, &units)?;
    for key in ["ID", "Process ID", "Kernel Name", "Context", "Stream"] {
        ensure!(
            labels.get(key) == Some(&""),
            "expected ncu raw metric and units rows, missing {key}"
        );
    }
    ensure!(
        !labels.contains_key("Metric Name"),
        "expected wide ncu raw output"
    );
    let split = header
        .iter()
        .position(|name| name.contains("__"))
        .context("no raw metrics in report")?;
    let mut remaining = 96usize * 1024 * 1024;
    let mut rows = vec![];
    let mut seen = BTreeSet::new();
    for (i, recorded) in records.enumerate() {
        let recorded = recorded?;
        let fields = record(&header, &recorded)?;
        let report_id = fields["ID"].parse::<u64>().context("invalid launch ID")?;
        let pid = fields["Process ID"]
            .parse::<u64>()
            .context("invalid launch pid")?;
        ensure!(
            seen.insert((pid, report_id)),
            "duplicate launch ID in process"
        );
        ensure!(!fields["Kernel Name"].is_empty(), "missing kernel label");
        let launch = header
            .iter()
            .take(split)
            .map(|key| (key, fields[key]))
            .collect::<BTreeMap<_, _>>();
        let device = fields
            .get("Device")
            .or_else(|| fields.get("device__attribute_display_name"));
        let mut row = json!({"kind":"ncu.metric","decoder":"ncu-raw-v1","index":i,"pid":pid,
            "dispatch":report_id,"device":device,"kernel":fields["Kernel Name"],"context":fields["Context"],
            "stream":fields["Stream"],"launch":launch,"scope":"vendor launch report","pass":null,
            "pass_visibility":"individual pass boundaries unknown","calculation":"vendor reported","additive":false});
        for (column, name) in header.iter().enumerate().skip(split) {
            let raw = fields[name];
            let value = machine_number(raw);
            row["column"] = json!(column);
            row["name"] = json!(name);
            row["unit"] = json!((!labels[name].is_empty()).then_some(labels[name]));
            row["raw"] = json!(raw);
            row["numeric"] = json!(value.is_number());
            row["value"] = value;
            push(&mut rows, row.clone(), &mut remaining)?;
        }
    }
    ensure!(!rows.is_empty(), "no Nsight Compute launch records");
    Ok(rows)
}

pub fn nsys(input: &[u8]) -> Result<Vec<Value>> {
    let (mut reader, header) = open(input)?;
    for key in [
        "Start (ns)",
        "Duration (ns)",
        "Device",
        "Ctx",
        "Strm",
        "Name",
    ] {
        ensure!(
            header.iter().any(|k| k == key),
            "expected cuda_gpu_trace CSV with {key}"
        );
    }
    let mut rows = vec![];
    let mut remaining = 96usize * 1024 * 1024;
    for (i, recorded) in reader.records().enumerate() {
        let recorded = recorded?;
        let fields = record(&header, &recorded)?;
        let start = fields["Start (ns)"]
            .parse::<i64>()
            .context("invalid start time")?;
        let duration = fields["Duration (ns)"]
            .parse::<i64>()
            .context("invalid duration")?;
        ensure!(duration >= 0, "negative GPU duration");
        let end = start.checked_add(duration).context("trace end overflow")?;
        let correlation = fields
            .get("CorrId")
            .or_else(|| fields.get("CorrID"))
            .filter(|s| !s.is_empty());
        let mut row = json!({"kind":"nsys.activity","decoder":"nsys-cuda-gpu-trace-v1","index":i,"native":fields,
            "start_ns":start,"end_ns":end,"clock":"nsys.report","duration_ns":duration,
            "name":fields["Name"],"device":fields["Device"],"context":fields["Ctx"],"stream":fields["Strm"],
            "correlation":correlation,"scope":"GPU activity","value":duration,"unit":"ns","pass":null,
            "graph":fields.get("Graph ID"),"node":fields.get("Graph Node ID")});
        if let Some(raw) = fields
            .get("Bytes")
            .or_else(|| fields.get("Bytes (B)"))
            .filter(|s| !s.is_empty())
        {
            let bytes = raw.parse::<u64>().context("invalid transfer byte count")?;
            row["transfer_bytes"] = json!(bytes);
            row["units"] = json!({"transfer_bytes":"bytes","duration_ns":"ns"});
        }
        push(&mut rows, row, &mut remaining)?;
    }
    Ok(rows)
}
