//! Offline NVIDIA exports. No device access, replay or implicit conversion.
//! Accept ncu --csv --page raw and nanosecond nsys stats traces for CUDA
//! activities, launch and execution, or API calls. Reject summary tables.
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

type Fields<'a> = BTreeMap<&'a str, &'a str>;

fn optional<'a>(fields: &Fields<'a>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| fields.get(k).copied().filter(|s| !s.trim().is_empty()))
}

fn integer(fields: &Fields, key: &str) -> Result<i64> {
    fields
        .get(key)
        .and_then(|s| s.parse().ok())
        .with_context(|| format!("invalid {key}"))
}

fn interval(fields: &Fields, start: &str, length: &str) -> Result<(i64, i64, i64)> {
    let begin = integer(fields, start)?;
    let duration = integer(fields, length)?;
    ensure!(duration >= 0, "negative trace duration");
    let end = begin.checked_add(duration).context("trace end overflow")?;
    Ok((begin, end, duration))
}

fn launch(fields: &Fields, row: &mut Value) -> Result<()> {
    let (host_start, host_end, host_ns) = interval(fields, "API Start (ns)", "API Dur (ns)")?;
    let (start, end, ns) = interval(fields, "Kernel Start (ns)", "Kernel Dur (ns)")?;
    let total = integer(fields, "Total Dur (ns)")?;
    ensure!(
        end.max(host_end).checked_sub(host_start) == Some(total) && host_start <= start,
        "inconsistent launch span"
    );
    row["kind"] = json!("nsys.kernel");
    row["scope"] = json!("kernel");
    row["start_ns"] = json!(start);
    row["end_ns"] = json!(end);
    row["duration_ns"] = json!(ns);
    row["host_start_ns"] = json!(host_start);
    row["host_end_ns"] = json!(host_end);
    row["host_duration_ns"] = json!(host_ns);
    row["total_duration_ns"] = json!(total);
    row["kernel"] = json!(fields["Kernel Name"]);
    row["name"] = row["kernel"].clone();
    row["api"] = json!(fields["API Function"]);
    row["device"] = json!(fields["DevId"]);
    if optional(fields, &["Queue Start (ns)", "Queue Dur (ns)"]).is_some() {
        let (queue_start, queue_end, queue_ns) =
            interval(fields, "Queue Start (ns)", "Queue Dur (ns)")?;
        ensure!(
            queue_start == host_end && queue_end == start,
            "inconsistent launch queue span"
        );
        row["queue_duration_ns"] = json!(queue_ns);
        row["units"]["queue_duration_ns"] = json!("ns");
    }
    row["units"]["host_duration_ns"] = json!("ns");
    row["units"]["total_duration_ns"] = json!("ns");
    Ok(())
}

fn activity(fields: &Fields, row: &mut Value) -> Result<()> {
    row["kind"] = json!("nsys.activity");
    row["scope"] = json!("GPU activity");
    row["device"] = json!(fields["Device"]);
    row["context"] = json!(fields["Ctx"]);
    row["stream"] = json!(fields["Strm"]);
    for (key, source) in [
        ("source_memory", "SrcMemKd"),
        ("destination_memory", "DstMemKd"),
        ("green_context", "GreenCtx"),
        ("graph", "Graph ID"),
        ("node", "Graph Node ID"),
        ("graph_launch", "Graph Launch ID"),
    ] {
        if let Some(raw) = optional(fields, &[source]) {
            row[key] = json!(raw)
        }
    }
    for (key, names, unit) in [
        ("transfer_bytes", &["Bytes", "Bytes (B)"][..], "bytes"),
        ("static_shared_bytes", &["StcSMem (B)"], "bytes"),
        ("dynamic_shared_bytes", &["DymSMem (B)"], "bytes"),
        ("registers_per_thread", &["Reg/Trd"], "count"),
    ] {
        if let Some(raw) = optional(fields, names) {
            row[key] = json!(
                raw.parse::<u64>()
                    .with_context(|| format!("invalid {key}"))?
            );
            row["units"][key] = json!(unit);
        }
    }
    for (name, keys) in [
        ("grid", ["GrdX", "GrdY", "GrdZ"]),
        ("block", ["BlkX", "BlkY", "BlkZ"]),
    ] {
        if keys.iter().all(|key| optional(fields, &[key]).is_some()) {
            row[name] = json!([
                integer(fields, keys[0])?,
                integer(fields, keys[1])?,
                integer(fields, keys[2])?
            ]);
        }
    }
    Ok(())
}

pub fn nsys(input: &[u8]) -> Result<Vec<Value>> {
    let (mut reader, header) = open(input)?;
    let columns = header.iter().collect::<BTreeSet<_>>();
    let has = |keys: &[&str]| keys.iter().all(|k| columns.contains(k));
    let kernel = has(&[
        "API Start (ns)",
        "API Dur (ns)",
        "API Function",
        "Kernel Start (ns)",
        "Kernel Dur (ns)",
        "Kernel Name",
        "DevId",
        "PID",
        "TID",
        "Total Dur (ns)",
    ]);
    let timed = has(&["Start (ns)", "Duration (ns)", "Name"]);
    let device = timed && has(&["Device", "Ctx", "Strm"]);
    let api = timed && has(&["Result"]) && (has(&["Pid", "Tid"]) || has(&["PID", "TID"]));
    ensure!(
        u8::from(device) + u8::from(kernel) + u8::from(api) == 1,
        "expected cuda_gpu_trace, cuda_kern_exec_trace or cuda_api_trace with nanosecond columns"
    );
    let mut rows = vec![];
    let mut remaining = 96usize * 1024 * 1024;
    for (i, recorded) in reader.records().enumerate() {
        let recorded = recorded?;
        let fields = record(&header, &recorded)?;
        let mut row = json!({"decoder":"nsys-cuda-trace-v2","index":i,"native":fields,"units":{"duration_ns":"ns"},
            "clock":"nsys.report","correlation":optional(&fields,&["CorrId","CorrID"]),"unit":"ns","pass":null,
            "pass_visibility":"individual pass boundaries unknown","additive":false});
        for (key, names) in [("pid", ["PID", "Pid"]), ("worker", ["TID", "Tid"])] {
            if let Some(id) = optional(&fields, &names) {
                row[key] = json!(
                    id.parse::<u64>()
                        .context("invalid process or thread identity")?
                );
            }
        }
        if kernel {
            launch(&fields, &mut row)?;
        } else {
            let (start, end, duration) = interval(&fields, "Start (ns)", "Duration (ns)")?;
            row["start_ns"] = json!(start);
            row["end_ns"] = json!(end);
            row["duration_ns"] = json!(duration);
            row["name"] = json!(fields["Name"]);
            if device {
                activity(&fields, &mut row)?;
            } else {
                row["kind"] = json!("nsys.api");
                row["scope"] = json!("host API");
                row["api"] = row["name"].clone();
                row["api_result"] = json!(fields["Result"]);
            }
        }
        row["value"] = row["duration_ns"].clone();
        push(&mut rows, row, &mut remaining)?;
    }
    Ok(rows)
}
