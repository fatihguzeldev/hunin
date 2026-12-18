//! pprof's gzip protobuf data, including source units and unresolved extensions.
mod costs;
mod schema;
mod wire;

use wire::{Message, Wire, children, extensions, message, number, packed};

pub use costs::{Costs, FunctionCost, costs};
pub use schema::schemas;

use crate::{Error, Extraction, Limits, Result, record};
use flate2::bufread::GzDecoder;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
};

fn string<'a>(strings: &[&'a str], index: u64) -> Result<&'a str> {
    strings
        .get(usize::try_from(index).map_err(|_| Error("pprof string index overflow".into()))?)
        .copied()
        .ok_or_else(|| Error("pprof string index out of range".into()))
}

fn value_type(fields: &Message, strings: &[&str]) -> Result<Value> {
    Ok(json!({
        "type": string(strings, number(fields, 1)?)?,
        "unit": string(strings, number(fields, 2)?)?,
        "extensions": extensions(fields, &[1, 2])
    }))
}

fn decompress(bytes: &[u8], limits: Limits) -> Result<Vec<u8>> {
    if bytes.len() > limits.max_input_bytes {
        return Err(Error("compressed pprof byte budget exceeded".into()));
    }
    let mut raw = vec![];
    let mut decoder = GzDecoder::new(bytes);
    (&mut decoder)
        .take((limits.max_input_bytes as u64).saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(|e| Error(e.to_string()))?;
    if raw.len() > limits.max_input_bytes {
        return Err(Error("decompressed pprof byte budget exceeded".into()));
    }
    if !decoder.into_inner().is_empty() {
        return Err(Error("trailing bytes after pprof gzip member".into()));
    }
    Ok(raw)
}

fn string_table<'a>(root: &Message<'a>, limits: Limits) -> Result<Vec<&'a str>> {
    let mut strings = vec![];
    for wire in root.get(&6).into_iter().flatten() {
        match wire {
            Wire::Bytes(bytes) => {
                if bytes.len() > limits.max_string_bytes {
                    return Err(Error("pprof string budget exceeded".into()));
                }
                strings.push(std::str::from_utf8(bytes).map_err(|e| Error(e.to_string()))?);
            }
            _ => return Err(Error("invalid pprof string table".into())),
        }
    }
    if strings.first().copied() != Some("") {
        return Err(Error("pprof string_table[0] must be empty".into()));
    }
    Ok(strings)
}

fn publish_header(
    root: &Message,
    strings: &[&str],
    subject: &str,
    out: &mut Extraction,
) -> Result<usize> {
    let sample_types = children(root, 1)
        .map(|v| value_type(&v?, strings))
        .collect::<Result<Vec<_>>>()?;
    if sample_types.is_empty() {
        return Err(Error("pprof has no value types".into()));
    }
    let mut period = None;
    for field in children(root, 11) {
        period = Some(field?);
    }
    let period_type = period
        .as_ref()
        .map(|v| value_type(v, strings))
        .transpose()?;
    let comments = packed(root, 13)?
        .into_iter()
        .map(|index| string(strings, index))
        .collect::<Result<Vec<_>>>()?;
    out.push(record(
        "profile".into(),
        "pprof.profile",
        subject,
        json!({
            "string_table": strings,
            "sample_types": sample_types,
            "period_type": period_type,
            "period": number(root, 12)? as i64,
            "time_nanos": number(root, 9)? as i64,
            "duration_nanos": number(root, 10)? as i64,
            "drop_frames": string(strings, number(root, 7)?)?,
            "keep_frames": string(strings, number(root, 8)?)?,
            "comments": comments,
            "default_sample_type": string(strings, number(root, 14)?)?,
            "doc_url": string(strings, number(root, 15)?)?,
            "extensions": extensions(root, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15])
        }),
    ))?;
    Ok(sample_types.len())
}

pub fn extract(bytes: &[u8], subject: &str, limits: Limits) -> Result<Extraction> {
    let raw = decompress(bytes, limits)?;
    let root = message(&raw)?;
    let dictionary_records = [2, 3, 4, 5]
        .into_iter()
        .map(|tag| root.get(&tag).map_or(0, Vec::len))
        .sum::<usize>();
    if dictionary_records >= limits.max_records {
        return Err(Error("pprof record budget exceeded".into()));
    }
    let strings = string_table(&root, limits)?;
    let mut out = Extraction::new(
        limits,
        json!({
            "format": "pprof-protobuf-v1",
            "units": "declared per value; no implicit CPU/wall conversion",
            "time": "profile epoch/time and duration are aggregate metadata; samples have no individual timestamps",
            "extensions": "unknown numbered fields retained with wire type and exact payload bytes"
        }),
    );
    out.schemas = schemas();
    let columns = publish_header(&root, &strings, subject, &mut out)?;
    let mut mappings = BTreeSet::new();
    let mut loss_locations = BTreeSet::new();
    let mut loss_samples = 0usize;
    let mut functions = BTreeMap::new();
    let mut locations = BTreeMap::new();
    for m in children(&root, 3) {
        let m = m?;
        let id = number(&m, 1)?;
        if id == 0 || !mappings.insert(id) {
            return Err(Error("duplicate/zero pprof mapping id".into()));
        }
        let start = number(&m, 2)?;
        let end = number(&m, 3)?;
        if end < start {
            return Err(Error("reversed pprof mapping".into()));
        }
        out.push(record(
            format!("mapping:{id}"),
            "pprof.mapping",
            subject,
            json!({
                "id": id,
                "memory_start": start,
                "memory_limit": end,
                "file_offset": number(&m, 4)?,
                "filename": string(&strings, number(&m, 5)?)?,
                "build_id": string(&strings, number(&m, 6)?)?,
                "has_functions": number(&m, 7)?!=0,
                "has_filenames": number(&m, 8)?!=0,
                "has_line_numbers": number(&m, 9)?!=0,
                "has_inline_frames": number(&m, 10)?!=0,
                "extensions": extensions(&m, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10])
            }),
        ))?;
    }
    for f in children(&root, 5) {
        let f = f?;
        let id = number(&f, 1)?;
        if id == 0 || functions.contains_key(&id) {
            return Err(Error("duplicate/zero pprof function id".into()));
        }
        let name = string(&strings, number(&f, 2)?)?;
        let file = string(&strings, number(&f, 4)?)?;
        functions.insert(id, (name, file));
        let mut row = record(
            format!("function:{id}"),
            "pprof.function",
            subject,
            json!({
                "id": id,
                "name": name,
                "system_name": string(&strings, number(&f, 3)?)?,
                "filename": file,
                "start_line": number(&f, 5)? as i64,
                "extensions": extensions(&f, &[1, 2, 3, 4, 5])
            }),
        );
        row.function = (!name.is_empty()).then(|| name.into());
        out.push(row)?;
    }
    for l in children(&root, 4) {
        let l = l?;
        let id = number(&l, 1)?;
        let mapping = number(&l, 2)?;
        if id == 0 || locations.contains_key(&id) || (mapping != 0 && !mappings.contains(&mapping))
        {
            return Err(Error("invalid pprof location identity/mapping".into()));
        }
        let mut lines = vec![];
        let mut projection = None;
        for line in children(&l, 4) {
            let line = line?;
            let function_id = number(&line, 1)?;
            let Some(&(name, file)) = functions.get(&function_id) else {
                return Err(Error(
                    "pprof inline frame references missing function".into(),
                ));
            };
            if [
                "runtime/pprof.lostProfileEvent",
                "runtime._LostExternalCode",
                "runtime._LostSIGPROFDuringAtomic64",
            ]
            .contains(&name)
            {
                loss_locations.insert(id);
            }
            let line_number = number(&line, 2)? as i64;
            let column = number(&line, 3)? as i64;
            if projection.is_none() {
                projection = Some((
                    name,
                    (!file.is_empty() && line_number > 0)
                        .then(|| format!("{file}:{line_number}:{column}")),
                ));
            }
            lines.push(json!({
                "function_id": function_id,
                "line": line_number,
                "column": column,
                "extensions": extensions(&line, &[1, 2, 3])
            }));
        }
        locations.insert(id, projection.clone());
        let mut row = record(
            format!("location:{id}"),
            "pprof.location",
            subject,
            json!({
                "id": id,
                "mapping_id": mapping,
                "address": number(&l, 3)?,
                "lines": lines,
                "is_folded": number(&l, 5)?!=0,
                "extensions": extensions(&l, &[1, 2, 3, 4, 5])
            }),
        );
        if let Some((name, location)) = projection {
            row.function = Some(name.into());
            row.location = location;
        }
        out.push(row)?;
    }
    for (index, sample) in children(&root, 2).enumerate() {
        let sample = sample?;
        let ids = packed(&sample, 1)?;
        if ids.iter().any(|id| loss_locations.contains(id)) {
            out.capture_complete = false;
            loss_samples += 1;
        }
        let values = packed(&sample, 2)?
            .into_iter()
            .map(|n| n as i64)
            .collect::<Vec<_>>();
        if values.len() != columns || ids.iter().any(|id| !locations.contains_key(id)) {
            return Err(Error(
                "pprof sample value cardinality or location reference invalid".into(),
            ));
        }
        let labels = children(&sample, 3)
            .map(|label| {
                let label = label?;
                Ok(json!({
                    "key": string(&strings, number(&label, 1)?)?,
                    "string": string(&strings, number(&label, 2)?)?,
                    "number": number(&label, 3)? as i64,
                    "number_unit": string(&strings, number(&label, 4)?)?,
                    "extensions": extensions(&label, &[1, 2, 3, 4])
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut row = record(
            format!("sample:{index}"),
            "pprof.sample",
            subject,
            json!({
                "location_ids": ids,
                "values": values,
                "labels": labels,
                "extensions": extensions(&sample, &[1, 2, 3])
            }),
        );
        if let Some(Some((name, location))) = ids.first().and_then(|id| locations.get(id)) {
            row.function = Some((*name).into());
            row.location = location.clone();
        }
        out.push(row)?;
    }
    if loss_samples > 0 {
        out.warnings.push(format!("{loss_samples} pprof rows contain Go runtime loss markers; original values and stacks retained"));
    }
    Ok(out)
}
