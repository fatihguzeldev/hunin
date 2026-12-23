//! Offline Instruments XML. Counter IDs belong to one accelerator and run.
//! In a multi-table export only the first node has a column dictionary.
use anyhow::{Context, Result, ensure};
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn layout(schema: &str) -> Option<&'static str> {
    Some(match schema {
        "gpu-counter-info" => {
            "timestamp counter-id name max-value accelerator-id description group-index type ring-buffer-count require-weighted-accumulation sample-interval"
        }
        "gpu-counter-value" => {
            "timestamp counter-id value accelerator-id sample-index ring-buffer-index"
        }
        "metal-gpu-counter-intervals" => {
            "start duration counter-id name label value percent-value color gpu group-index is-percentage ring-buffer-index"
        }
        "metal-application-encoders-list" => {
            "start duration thread process gpu frame-number cmdbuffer-label cmdbuffer-label-indexed encoder-label encoder-label-indexed event-type cmdbuffer-id encoder-id"
        }
        "metal-application-command-buffer-submissions" => {
            "start duration event-type gpu track-label num-encoders encoder-time process thread event-icon event-label encoder-time-label frame-number color cmdbuffer-id"
        }
        "metal-application-intervals" => {
            "start duration process gpu event-depth event-label event-priority connection-UUID color thread event-type cmdbuffer-id encoder-id"
        }
        "metal-command-buffer-completed" => "timestamp cmdbuffer-id commit-id",
        "metal-command-buffer-to-accelerator-id" => "timestamp cmdbuffer-id accelerator-id",
        "metal-resource-allocations" => {
            "timestamp duration process thread resource-id parent-resource-id label vidmem-bytes sysmem-bytes resource-size event-label gpu resource-type event-type backtrace event-icon"
        }
        "metal-residency-set-interval" => {
            "start duration residency-set-id label event-priority event-type event-depth color process gpu event-label"
        }
        "metal-object-label" => "timestamp object-id frame-number label object-type pid",
        _ => return None,
    })
}

fn infer(types: &[&str]) -> Option<&'static str> {
    // Two three-column command-buffer schemas have identical types. Never
    // interpret the last field as a device ID without a dictionary.
    Some(match types {
        [
            "event-time",
            "uint32",
            "gpu-counter-name",
            "uint64",
            "uint64",
            "string",
            "uint32",
            "string",
            "uint32",
            "boolean",
            "uint32",
        ] => "gpu-counter-info",
        [
            "event-time",
            "uint32",
            "fixed-decimal",
            "uint64",
            "uint32",
            "uint32",
        ] => "gpu-counter-value",
        [
            "start-time",
            "duration",
            "uint32",
            "gpu-counter-name",
            "formatted-label",
            "fixed-decimal",
            "percent",
            "uint32",
            "metal-device-name",
            "uint32",
            "boolean",
            "uint32",
        ] => "metal-gpu-counter-intervals",
        [
            "start-time",
            "duration",
            "thread",
            "process",
            "metal-device-name",
            "gpu-frame-number",
            _,
            _,
            _,
            _,
            "metal-event-name",
            "metal-command-buffer-id",
            "metal-command-buffer-id",
        ] => "metal-application-encoders-list",
        [
            "start-time",
            "duration",
            "metal-event-name",
            "metal-device-name",
            _,
            "uint32",
            _,
            "process",
            "thread",
            _,
            _,
            _,
            _,
            _,
            "metal-command-buffer-id",
        ] => "metal-application-command-buffer-submissions",
        [
            "start-time",
            "duration",
            "process",
            "metal-device-name",
            "metal-nesting-level",
            _,
            _,
            _,
            _,
            "thread",
            "metal-event-name",
            "metal-command-buffer-id",
            "metal-command-buffer-id",
        ] => "metal-application-intervals",
        [
            "start-time",
            _,
            "process",
            "thread",
            "gpu-hardware-trace",
            _,
            _,
            _,
            _,
            _,
            _,
            "metal-device-name",
            _,
            "gpu-memory-event-name",
            _,
            _,
        ] => "metal-resource-allocations",
        _ => return None,
    })
}

type Dictionary<'a> = BTreeMap<&'a str, Node<'a, 'a>>;

fn resolve<'a>(node: Node<'a, 'a>, ids: &Dictionary<'a>) -> Result<Node<'a, 'a>> {
    let Some(key) = node.attribute("ref") else {
        return Ok(node);
    };
    let value = *ids.get(key).context("missing Instruments reference")?;
    ensure!(
        node.tag_name() == value.tag_name() && value.attribute("ref").is_none(),
        "invalid Instruments reference"
    );
    Ok(value)
}

fn scalar(node: Node, ids: &Dictionary) -> Result<Value> {
    let node = resolve(node, ids)?;
    let text = node.text().unwrap_or_default();
    ensure!(text.len() <= 65536, "Instruments field exceeds limit");
    Ok(match node.tag_name().name() {
        "sentinel" => Value::Null,
        "process" | "thread" => {
            let tag = if node.has_tag_name("process") {
                "pid"
            } else {
                "tid"
            };
            let id = node
                .children()
                .find(|v| v.has_tag_name(tag))
                .context("missing process or thread ID")?;
            json!(
                resolve(id, ids)?
                    .text()
                    .context("missing ID")?
                    .parse::<u64>()?
            )
        }
        "start-time" | "event-time" => json!(text.parse::<i64>()?),
        "duration"
        | "uint32"
        | "uint64"
        | "metal-command-buffer-id"
        | "gpu-hardware-trace"
        | "size-in-bytes"
        | "gpu-frame-number" => json!(text.parse::<u64>()?),
        "boolean" => match text {
            "0" => json!(false),
            "1" => json!(true),
            _ => anyhow::bail!("invalid Instruments boolean"),
        },
        _ => json!(node.text().or_else(|| node.attribute("fmt"))),
    })
}

fn project(schema: &str, fields: &Value) -> Result<Value> {
    let mut row = json!({"decoder":"metal-xml-v1","table":schema,"kind":"gpu.activity","scope":"Instruments event",
        "name":fields.get("event-type").cloned().unwrap_or_else(|| json!(schema)),
        "clock":"xctrace.run","additive":false,"pass_visibility":"individual pass boundaries unknown"});
    if let Some(start) = fields
        .get("timestamp")
        .or_else(|| fields.get("start"))
        .and_then(Value::as_i64)
    {
        row["start_ns"] = json!(start);
        if let Some(duration) = fields["duration"].as_u64() {
            row["duration_ns"] = json!(duration);
            row["end_ns"] = json!(
                start
                    .checked_add_unsigned(duration)
                    .context("Metal interval overflow")?
            );
        }
    }
    for (field, key) in [
        ("accelerator-id", "device"),
        ("gpu", "device_name"),
        ("process", "pid"),
        ("pid", "pid"),
        ("thread", "worker"),
        ("cmdbuffer-id", "command_buffer"),
        ("encoder-id", "encoder"),
        ("cmdbuffer-label", "command_buffer_label"),
        ("encoder-label", "encoder_label"),
        ("counter-id", "counter_id"),
        ("sample-index", "sample_index"),
        ("ring-buffer-index", "ring_buffer_index"),
        ("resource-id", "resource"),
        ("resource-size", "allocation_bytes"),
        ("residency-set-id", "residency"),
    ] {
        if let Some(value) = fields
            .get(field)
            .filter(|v| !v.is_null() && v.as_u64() != Some(u64::MAX))
        {
            row[key] = value.clone();
        }
    }
    let scope = match schema {
        "gpu-counter-info" => {
            row["name"] = fields["name"].clone();
            row["definition"] = fields["description"].clone();
            row["unit"] = fields["type"].clone();
            "device counter definition"
        }
        "gpu-counter-value" | "metal-gpu-counter-intervals" => {
            row["kind"] = json!("gpu.metric");
            row["calculation"] = json!("opaque Instruments measurement");
            row["raw"] = fields["value"].clone();
            if let Some(v) = fields["value"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite())
            {
                row["value"] = json!(v);
            } else {
                row["valid"] = json!(false);
                row["reason"] = json!("counter value unavailable");
            }
            if schema == "metal-gpu-counter-intervals" {
                row["name"] = fields["name"].clone();
                if fields["is-percentage"] == true {
                    row["unit"] = json!("Percentage");
                }
            }
            "device"
        }
        "metal-application-encoders-list" => "host encoding",
        "metal-application-command-buffer-submissions" => "host submission",
        "metal-application-intervals" => "Metal application",
        "metal-command-buffer-completed" => "command buffer completion",
        "metal-resource-allocations" | "metal-residency-set-interval" => {
            row["kind"] = json!("gpu.resource");
            row["memory_event"] = fields["event-type"].clone();
            "resource"
        }
        _ => "Instruments event",
    };
    row["scope"] = json!(scope);
    Ok(row)
}

pub fn decode(bytes: &[u8], bindings: Option<&Value>) -> Result<Vec<Value>> {
    ensure!(bytes.len() <= 32 << 20, "Metal XML exceeds 32 MiB");
    let doc = Document::parse_with_options(
        std::str::from_utf8(bytes)?,
        ParsingOptions {
            nodes_limit: 1_000_000,
            ..Default::default()
        },
    )?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name("trace-query-result"),
        "expected Instruments query result"
    );
    let mut ids = Dictionary::new();
    for node in root.descendants() {
        if let Some(id) = node.attribute("id") {
            ensure!(
                ids.insert(id, node).is_none(),
                "duplicate Instruments dictionary entry"
            );
        }
    }
    let mut rows = vec![];
    let mut dictionary = BTreeMap::new();
    let mut budget = 64usize << 20;
    let mut recognized = false;
    for table in root.children().filter(|e| e.has_tag_name("node")) {
        let path = table
            .attribute("xpath")
            .context("unidentified Instruments table")?;
        let (run, id) = path
            .rsplit_once("/table[")
            .context("invalid Instruments table path")?;
        let index = id
            .strip_suffix(']')
            .context("invalid table index")?
            .parse::<usize>()?
            .checked_sub(1)
            .context("invalid table index")?;
        let schema = table.children().find(|v| v.has_tag_name("schema"));
        let supplied = schema
            .and_then(|s| s.attribute("name"))
            .or_else(|| bindings.and_then(|v| v["tables"].get(index)?.as_str()));
        let mut names = vec![];
        if let Some(schema) = schema {
            let mut seen = BTreeSet::new();
            for column in schema.children().filter(|c| c.has_tag_name("col")) {
                let name = column
                    .children()
                    .find(|c| c.has_tag_name("mnemonic"))
                    .and_then(|v| v.text())
                    .context("missing Instruments column")?;
                ensure!(
                    !name.is_empty() && name.len() <= 256 && seen.insert(name) && seen.len() <= 256,
                    "invalid Instruments column"
                );
                names.push(name);
            }
        }
        if supplied.is_some_and(|s| s.starts_with("metal-") || s.starts_with("gpu-")) {
            recognized = true;
        }
        for record in table.children().filter(|v| v.has_tag_name("row")) {
            ensure!(rows.len() < 175_000, "Metal row limit");
            let cells = record
                .children()
                .filter(Node::is_element)
                .collect::<Vec<_>>();
            let types = cells
                .iter()
                .map(|v| v.tag_name().name())
                .collect::<Vec<_>>();
            let table_name = supplied.or_else(|| infer(&types)).unwrap_or("unidentified");
            let keys = if names.is_empty() {
                layout(table_name)
                    .unwrap_or("")
                    .split_whitespace()
                    .collect::<Vec<_>>()
            } else {
                names.clone()
            };
            ensure!(
                !cells.is_empty()
                    && cells.len() <= 256
                    && (keys.is_empty() || keys.len() == cells.len()),
                "inconsistent Metal export layout"
            );
            let mut fields = json!({});
            for (i, cell) in cells.iter().enumerate() {
                let name = keys
                    .get(i)
                    .map(|k| k.to_string())
                    .unwrap_or_else(|| i.to_string());
                fields[name] = scalar(*cell, &ids)?;
            }
            let mut row = project(table_name, &fields)?;
            row["index"] = json!(rows.len());
            row["epoch"] = json!(run);
            row["table_index"] = json!(index + 1);
            row["native"] = fields;
            row["native_types"] = json!(types);
            if table_name == "gpu-counter-info"
                && row["device"].is_u64()
                && row["counter_id"].is_u64()
            {
                let key = json!([run, row["device"], row["counter_id"]]).to_string();
                dictionary
                    .entry(key)
                    .and_modify(|item| *item = None)
                    .or_insert(Some(rows.len()));
            }
            budget = budget
                .checked_sub(serde_json::to_vec(&row)?.len())
                .context("Metal export expansion limit")?;
            rows.push(row);
        }
    }
    ensure!(recognized, "expected a Metal or GPU instrument");
    for i in 0..rows.len() {
        if rows[i]["table"] != "gpu-counter-value" {
            continue;
        }
        let key = json!([rows[i]["epoch"], rows[i]["device"], rows[i]["counter_id"]]).to_string();
        if let Some(Some(entry)) = dictionary.get(&key) {
            for name in ["name", "definition", "unit"] {
                budget = budget
                    .checked_sub(serde_json::to_vec(&rows[*entry][name])?.len())
                    .context("Metal dictionary expansion limit")?;
                rows[i][name] = rows[*entry][name].clone();
            }
            rows[i]["dictionary_index"] = json!(entry);
        } else {
            rows[i]["dictionary_status"] = json!("missing or ambiguous device counter definition");
        }
    }
    Ok(rows)
}
