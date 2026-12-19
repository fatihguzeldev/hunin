//! pprof's gzip protobuf data, including source units and unresolved extensions.
mod costs;
mod schema;
mod stream;
mod wire;

use wire::{Message, children, extensions, message, number, packed};

pub use costs::{Costs, FunctionCost, costs};
pub use schema::schemas;

use crate::profile::Index;
use crate::{Error, Extraction, Limits, Result, record};
use serde_json::{Value, json};

fn string(strings: &Index<String>, index: u64) -> Result<String> {
    strings
        .get(index)?
        .ok_or_else(|| Error("pprof string index out of range".into()))
}

fn value_type(fields: &Message, strings: &Index<String>) -> Result<Value> {
    Ok(json!({
        "type": string(strings, number(fields, 1)?)?,
        "unit": string(strings, number(fields, 2)?)?,
        "extensions": extensions(fields, &[1, 2])
    }))
}

// repeated references to one dictionary value can expand far beyond the
// wire size. charge each projection before accumulating the next element.
fn projected<T: serde::Serialize>(values: impl Iterator<Item = Result<T>>) -> Result<Vec<T>> {
    let mut remaining = hunin_core::records::MAX_RECORD_BYTES;
    let mut result = Vec::new();
    for item in values {
        let item = item?;
        let bytes = serde_json::to_vec(&item).map_err(|e| Error(e.to_string()))?;
        remaining = remaining
            .checked_sub(bytes.len() + 1)
            .ok_or_else(|| Error("pprof projection exceeds record limit".into()))?;
        result.push(item);
    }
    Ok(result)
}

fn publish_header(
    root: &Message,
    strings: &Index<String>,
    subject: &str,
    out: &mut Extraction,
    inline: Option<Vec<String>>,
    count: u64,
) -> Result<usize> {
    let sample_types = projected(children(root, 1).map(|v| value_type(&v?, strings)))?;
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
    let comments = projected(
        packed(root, 13)?
            .into_iter()
            .map(|index| string(strings, index)),
    )?;
    out.push(record(
        "profile".into(),
        "pprof.profile",
        subject,
        json!({
            "string_table": inline,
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
    if inline.is_none() {
        for index in 0..count {
            out.push(record(
                format!("string:{index}"),
                "pprof.string",
                subject,
                json!({"index":index,"text":string(strings,index)?}),
            ))?;
        }
    }
    Ok(sample_types.len())
}

pub fn extract(bytes: &[u8], subject: &str, limits: Limits) -> Result<Extraction> {
    if bytes.len() > limits.max_input_bytes {
        return Err(Error("compressed pprof byte budget exceeded".into()));
    }
    extract_reader(bytes, subject, limits, None)
}

pub(crate) fn extract_reader(
    reader: impl std::io::BufRead,
    subject: &str,
    limits: Limits,
    area: Option<&std::path::Path>,
) -> Result<Extraction> {
    let stream::Profile {
        header,
        names: strings,
        count,
        inline,
        groups: [samples, mapping_rows, location_rows, function_rows],
    } = stream::split(reader, limits, area)?;
    let root = message(&header)?;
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
    if let Some(area) = area {
        out.enable_spill(area)?;
    }
    let columns = publish_header(&root, &strings, subject, &mut out, inline, count)?;
    let mappings = Index::new(area)?;
    let loss_locations = Index::new(area)?;
    let mut loss_samples = 0usize;
    let functions = Index::new(area)?;
    let locations = Index::new(area)?;
    for m in mapping_rows.rows()? {
        let bytes = m?;
        let m = message(&bytes)?;
        let id = number(&m, 1)?;
        if id == 0 || !mappings.insert(id, ())? {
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
    for f in function_rows.rows()? {
        let bytes = f?;
        let f = message(&bytes)?;
        let id = number(&f, 1)?;
        if id == 0 || functions.get(id)?.is_some() {
            return Err(Error("duplicate/zero pprof function id".into()));
        }
        let name = string(&strings, number(&f, 2)?)?;
        let file = string(&strings, number(&f, 4)?)?;
        functions.insert(id, (name.clone(), file.clone()))?;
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
        row.function = (!name.is_empty()).then_some(name);
        out.push(row)?;
    }
    for l in location_rows.rows()? {
        let bytes = l?;
        let l = message(&bytes)?;
        let id = number(&l, 1)?;
        let mapping = number(&l, 2)?;
        if id == 0
            || locations.get(id)?.is_some()
            || (mapping != 0 && mappings.get(mapping)?.is_none())
        {
            return Err(Error("invalid pprof location identity/mapping".into()));
        }
        let mut lines = vec![];
        let mut projection = None;
        for line in children(&l, 4) {
            let line = line?;
            let function_id = number(&line, 1)?;
            let Some((name, file)) = functions.get(function_id)? else {
                return Err(Error(
                    "pprof inline frame references missing function".into(),
                ));
            };
            if [
                "runtime/pprof.lostProfileEvent",
                "runtime._LostExternalCode",
                "runtime._LostSIGPROFDuringAtomic64",
            ]
            .contains(&name.as_str())
            {
                loss_locations.insert(id, ())?;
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
        locations.insert(id, projection.clone())?;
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
            row.function = Some(name);
            row.location = location;
        }
        out.push(row)?;
    }
    for (index, sample) in samples.rows()?.enumerate() {
        let bytes = sample?;
        let sample = message(&bytes)?;
        let ids = packed(&sample, 1)?;
        let mut lost = false;
        let mut leaf = None;
        for (position, &id) in ids.iter().enumerate() {
            let entry = locations
                .get(id)?
                .ok_or_else(|| Error("pprof sample references missing location".into()))?;
            if position == 0 {
                leaf = entry;
            }
            lost |= loss_locations.get(id)?.is_some();
        }
        if lost {
            out.capture_complete = false;
            loss_samples += 1;
        }
        let values = packed(&sample, 2)?
            .into_iter()
            .map(|n| n as i64)
            .collect::<Vec<_>>();
        if values.len() != columns {
            return Err(Error(
                "pprof sample value cardinality or location reference invalid".into(),
            ));
        }
        let labels = projected(children(&sample, 3).map(|label| {
            let label = label?;
            Ok(json!({
                "key": string(&strings, number(&label, 1)?)?,
                "string": string(&strings, number(&label, 2)?)?,
                "number": number(&label, 3)? as i64,
                "number_unit": string(&strings, number(&label, 4)?)?,
                "extensions": extensions(&label, &[1, 2, 3, 4])
            }))
        }))?;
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
        if let Some((name, location)) = leaf {
            row.function = Some(name);
            row.location = location;
        }
        out.push(row)?;
    }
    if loss_samples > 0 {
        out.warnings.push(format!("{loss_samples} pprof rows contain Go runtime loss markers; original values and stacks retained"));
    }
    Ok(out)
}
