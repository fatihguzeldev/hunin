// Offline symbolization accepts bytes the project already owns. A recorded
// path, URL or split-debug reference never starts another read.
use crate::{
    dwarf::{self, Symbols},
    windows::symbols as pdb,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

fn dwarf_files(format: &str, bytes: &[u8]) -> Result<Vec<Symbols>> {
    let files = match format {
        "elf-debug" => vec![Symbols::elf(bytes)?],
        "macho-debug" => Symbols::macho_files(bytes)?,
        _ => bail!("expected elf-debug, macho-debug or pdb"),
    };
    ensure!(
        files.iter().all(|file| file.build.is_some()),
        "debug file has no build identity"
    );
    Ok(files)
}

pub fn inspect(format: &str, bytes: &[u8]) -> Result<Vec<Value>> {
    if format == "pdb" {
        return Ok(vec![
            json!({"kind":"debug.image","format":format,"build":pdb::identity(bytes)?}),
        ]);
    }
    Ok(dwarf_files(format, bytes)?
        .into_iter()
        .map(|file| {
            let mut info =
                json!({"kind":"debug.image","format":format,"build":file.build,"arch":file.arch});
            if let Some(slice) = file.slice {
                info["slice"] = slice;
            }
            info
        })
        .collect())
}

// Verify the PC transformation captured at load time. A split ELF file
// may have no executable bytes. In that case the original mapping is the
// basis for the relative PC, not a segment guessed from the debug file.
fn location(frame: &Value, file: &Symbols) -> Option<u64> {
    let map = &frame["mapping"];
    if let Some(address) = frame["address"].as_u64() {
        if ["arch", "process_arch"]
            .iter()
            .any(|k| frame[*k].is_string() && frame[*k] != file.arch)
        {
            return None;
        }
        let (start, length) = file.text?;
        let pcs = frame["addresses"].as_array()?;
        if frame["addresses_truncated"] != false || pcs.len() != 1 || pcs[0] != address {
            return None;
        }
        let offset = address.checked_sub(map.as_u64()?)?;
        return start.checked_add(offset).filter(|_| offset < length);
    }
    let raw = frame["address"].as_str()?.strip_prefix("0x")?;
    let pc = u64::from_str_radix(raw, 16)
        .ok()?
        .checked_sub(u64::from(frame["return_address"] == true))?;
    let relative = frame["virtual_address"].as_u64()?;
    if frame["arch"] != file.arch
        || frame["image_sha256"]
            .as_str()
            .is_none_or(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return None;
    }
    if let Some((start, length)) = file.text {
        let offset = pc.checked_sub(map["base"].as_u64()?)?;
        if map["text"] != start
            || offset >= length
            || pc >= map["end"].as_u64()?
            || start.checked_add(offset)? != relative
        {
            return None;
        }
    } else {
        let offset = pc
            .checked_sub(map.as_u64()?)?
            .checked_add(frame["mapping_offset"].as_u64()?)?;
        let segment = &frame["load_segment"];
        let start = segment["address"].as_u64()?;
        let delta = offset.checked_sub(segment["offset"].as_u64()?)?;
        if pc >= frame["mapping_end"].as_u64()?
            || frame["file_offset"] != offset
            || start.checked_add(delta)? != relative
            || !file.matches_load(start, relative)
        {
            return None;
        }
    }
    Some(relative)
}

pub fn symbolize(rows: &mut [Value], format: &str, bytes: &[u8]) -> Result<Value> {
    if format == "pdb" {
        return pdb::retained(rows, bytes);
    }
    let files = dwarf_files(format, bytes)?;
    let mut used = vec![false; files.len()];
    let mut remaining = 16usize << 20;
    let mut matched = 0usize;
    let mut resolved = 0usize;
    for row in rows {
        let Some(stack) = row.get_mut("stack").and_then(Value::as_array_mut) else {
            continue;
        };
        for frame in stack {
            let Some(build) = frame["build"].as_str() else {
                continue;
            };
            let Some((index, file)) = files
                .iter()
                .enumerate()
                .find(|(_, f)| f.build.as_deref() == Some(build))
            else {
                continue;
            };
            let Some(pc) = location(frame, file) else {
                continue;
            };
            used[index] = true;
            matched += 1;
            if let Some(fields) = file.lookup(pc)? {
                remaining = remaining
                    .checked_sub(
                        serde_json::to_vec(&fields)?.len() + serde_json::to_vec(frame)?.len(),
                    )
                    .context("debug projection exceeds 16 MiB, narrow the source")?;
                let prior = frame.clone();
                frame
                    .as_object_mut()
                    .context("invalid frame")?
                    .remove("original");
                dwarf::apply(frame, fields);
                frame["prior_frame"] = prior;
                resolved += 1;
            }
        }
    }
    ensure!(
        matched > 0,
        "no frame matches the debug build, architecture and load mapping"
    );
    ensure!(
        resolved > 0,
        "no matching DWARF locations in the retained debug file"
    );
    let images: Vec<_> = files
        .iter()
        .zip(used)
        .filter(|(_, used)| *used)
        .map(|(file, _)| json!({"build":file.build,"arch":file.arch}))
        .collect();
    let mut report = json!({"method":"DWARF","matched":matched,"resolved":resolved,
        "basis":"reported image identity, load mapping and virtual address","version":1});
    if let [image] = images.as_slice() {
        report["build"] = image["build"].clone();
        report["arch"] = image["arch"].clone();
    } else {
        report["images"] = json!(images);
    }
    Ok(report)
}
