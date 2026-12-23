//! Portable profile.proto reader. Wire order is preserved in the native
//! columns. Only the projected stack runs from root to leaf.
mod wire;

use anyhow::{Context, Result, bail, ensure};
use flate2::bufread::GzDecoder;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Read};
use wire::{Message, Wire, children, extensions, message, number, packed};

const LIMIT: usize = 32 * 1024 * 1024;

struct Mapping<'a> {
    build: &'a str,
    start: u64,
    limit: u64,
    offset: u64,
}

fn project(remaining: &mut usize, value: &Value) -> Result<()> {
    *remaining = remaining
        .checked_sub(serde_json::to_vec(value)?.len())
        .context("pprof dictionary expansion exceeds limit")?;
    Ok(())
}

pub fn decode(input: &[u8]) -> Result<Vec<Value>> {
    ensure!(input.len() <= LIMIT, "pprof input exceeds byte limit");
    let mut bytes = Vec::new();
    let raw = if input.starts_with(&[31, 139]) {
        let mut gzip = GzDecoder::new(input);
        (&mut gzip).take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= LIMIT,
            "decompressed pprof exceeds byte limit"
        );
        ensure!(
            gzip.into_inner().is_empty(),
            "trailing bytes after pprof gzip member"
        );
        bytes.as_slice()
    } else {
        input
    };
    let root = message(raw)?;
    let mut budget = 128 * 1024 * 1024;
    let mut strings = Vec::new();
    for item in root.get(&6).into_iter().flatten() {
        let Wire::Bytes(bytes) = item else {
            bail!("invalid pprof string")
        };
        ensure!(bytes.len() <= 65536, "pprof string exceeds limit");
        strings.push(std::str::from_utf8(bytes)?);
    }
    ensure!(
        strings.first() == Some(&""),
        "pprof string_table[0] must be empty"
    );
    let string = |id: u64| -> Result<&str> {
        strings
            .get(usize::try_from(id)?)
            .copied()
            .context("pprof string index out of range")
    };
    let text = |m: &Message, tag| string(number(m, tag)?);
    let kind = |m: Result<Message>| -> Result<Value> {
        let m = m?;
        Ok(json!({"type":text(&m,1)?,"unit":text(&m,2)?,"extensions":extensions(&m,&[1,2])}))
    };
    let mut types = Vec::new();
    for ty in children(&root, 1).map(kind) {
        ensure!(types.len() < 128, "too many pprof weight columns");
        let ty = ty?;
        project(&mut budget, &ty)?;
        types.push(ty);
    }
    ensure!(!types.is_empty(), "pprof has no value types");
    let period_type = children(&root, 11).map(kind).last().transpose()?;
    let mut comments = vec![];
    for id in packed(&root, 13)? {
        let comment = string(id)?;
        budget = budget
            .checked_sub(comment.len() + 1)
            .context("pprof comment limit exceeded")?;
        comments.push(comment);
    }
    let mut out = vec![
        json!({"kind":"pprof.profile","decoder":"pprof-v1","sample_types":types,
        "string_table":strings,"period_type":period_type,"period":number(&root,12)? as i64,
        "time_nanos":number(&root,9)? as i64,"duration_nanos":number(&root,10)? as i64,
        "drop_frames":text(&root,7)?,"keep_frames":text(&root,8)?,"comments":comments,
        "default_sample_type":text(&root,14)?,"doc_url":text(&root,15)?,
        "extensions":extensions(&root,&[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15])}),
    ];
    let mut mappings = BTreeMap::new();
    for m in children(&root, 3) {
        let m = m?;
        let id = number(&m, 1)?;
        let mapping = Mapping {
            start: number(&m, 2)?,
            limit: number(&m, 3)?,
            offset: number(&m, 4)?,
            build: text(&m, 6)?,
        };
        ensure!(mapping.start <= mapping.limit, "reversed pprof mapping");
        let row = json!({"kind":"pprof.mapping","id":id,"build_id":mapping.build,"memory_start":mapping.start,
            "memory_limit":mapping.limit,"file_offset":mapping.offset,"filename":text(&m,5)?,
            "has_functions":number(&m,7)?!=0,"has_filenames":number(&m,8)?!=0,
            "has_line_numbers":number(&m,9)?!=0,"has_inline_frames":number(&m,10)?!=0,
            "extensions":extensions(&m,&[1,2,3,4,5,6,7,8,9,10])});
        ensure!(
            id != 0 && mappings.insert(id, mapping).is_none(),
            "duplicate/zero pprof mapping id"
        );
        project(&mut budget, &row)?;
        out.push(row);
    }
    let mut functions = BTreeMap::new();
    for f in children(&root, 5) {
        let f = f?;
        let id = number(&f, 1)?;
        let name = text(&f, 2)?;
        let file = text(&f, 4)?;
        ensure!(
            id != 0 && functions.insert(id, (name, file)).is_none(),
            "duplicate/zero pprof function id"
        );
        let row = json!({"kind":"pprof.function","id":id,"name":name,"filename":file,
            "system_name":text(&f,3)?,"start_line":number(&f,5)? as i64,
            "extensions":extensions(&f,&[1,2,3,4,5])});
        project(&mut budget, &row)?;
        out.push(row);
    }
    let mut locations = BTreeMap::new();
    for l in children(&root, 4) {
        let l = l?;
        let id = number(&l, 1)?;
        let mapping = number(&l, 2)?;
        let address = number(&l, 3)?;
        // A location can be a bare PC. Keep its image and offset even if
        // the file named in the profile is absent and no lines were embedded.
        let mut base = json!({"name":null,"mapping":mapping,"address":address,"location_id":id});
        if mapping != 0 {
            let image = mappings.get(&mapping).context("missing pprof mapping")?;
            base["build"] = json!(image.build);
            base["mapping_start"] = json!(image.start);
            base["mapping_end"] = json!(image.limit);
            base["mapping_offset"] = json!(image.offset);
            if (image.start..image.limit).contains(&address) {
                base["file_offset"] = json!(image.offset.checked_add(address - image.start));
            }
        }
        let mut lines = vec![];
        let mut frames = vec![];
        for line in children(&l, 4) {
            let line = line?;
            let function = number(&line, 1)?;
            let (name, file) = functions
                .get(&function)
                .context("pprof inline frame references missing function")?;
            let line_number = number(&line, 2)? as i64;
            let column = number(&line, 3)? as i64;
            let mut frame = base.clone();
            frame["name"] = json!(name);
            frame["file"] = json!(file);
            frame["id"] = json!(function);
            frame["line"] = json!(line_number);
            frame["column"] = json!(column);
            frame["inline_depth"] = json!(frames.len());
            project(&mut budget, &frame)?;
            frames.push(frame);
            lines.push(json!({"function_id":function,"line":line_number,"column":column,"extensions":extensions(&line,&[1,2,3])}));
        }
        if frames.is_empty() {
            project(&mut budget, &base)?;
            frames.push(base);
        }
        ensure!(
            id != 0 && locations.insert(id, frames).is_none(),
            "duplicate/zero pprof location id"
        );
        let row = json!({"kind":"pprof.location","id":id,"mapping_id":mapping,"address":address,"lines":lines,
            "is_folded":number(&l,5)?!=0,"extensions":extensions(&l,&[1,2,3,4,5])});
        project(&mut budget, &row)?;
        out.push(row);
    }
    for (index, sample) in children(&root, 2).enumerate() {
        let sample = sample?;
        let ids = packed(&sample, 1)?;
        let mut stack = Vec::new();
        for id in ids.iter().rev() {
            let frames = locations
                .get(id)
                .context("pprof sample references missing location")?;
            for frame in frames.iter().rev() {
                ensure!(stack.len() < 4096, "pprof stack depth exceeds limit");
                project(&mut budget, frame)?;
                stack.push(frame.clone());
            }
        }
        let values = packed(&sample, 2)?
            .into_iter()
            .map(|n| n as i64)
            .collect::<Vec<_>>();
        ensure!(
            types.len() == values.len(),
            "pprof sample value cardinality mismatch"
        );
        let mut weights = vec![];
        for (ty, value) in types.iter().zip(&values) {
            project(&mut budget, ty)?;
            weights.push(json!({"type":ty["type"],"unit":ty["unit"],"value":value}));
        }
        let mut labels = Vec::new();
        for label in children(&sample, 3) {
            let l = label?;
            let label = json!({"key":text(&l,1)?,"string":text(&l,2)?,"number":number(&l,3)? as i64,"number_unit":text(&l,4)?,"extensions":extensions(&l,&[1,2,3,4])});
            project(&mut budget, &label)?;
            labels.push(label);
        }
        let lost = stack.iter().any(|frame| {
            matches!(
                frame["name"].as_str(),
                Some(
                    "runtime/pprof.lostProfileEvent"
                        | "runtime._LostExternalCode"
                        | "runtime._LostSIGPROFDuringAtomic64"
                )
            )
        });
        let row = json!({"kind":"pprof.sample","index":index,"location_ids":ids,"values":values,
            "labels":labels,"stack":stack,"weights":weights,"lost":lost,"extensions":extensions(&sample,&[1,2,3])});
        project(&mut budget, &row)?;
        out.push(row);
    }
    Ok(out)
}
