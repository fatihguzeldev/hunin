use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use pdb_addr2line::{ContextPdbData, pdb::PDB};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Cursor,
};

fn readable(name: &str) -> String {
    if name.starts_with('?')
        && let Ok(value) = msvc_demangler::demangle(name, msvc_demangler::DemangleFlags::llvm())
    {
        return value;
    }
    if let Ok(value) = rustc_demangle::try_demangle(name) {
        return format!("{value:#}");
    }
    name.to_owned()
}

fn signature(bytes: &[u8]) -> Result<String> {
    let mut file = PDB::open(Cursor::new(bytes))?;
    let info = file.pdb_information()?;
    let age = file.debug_information()?.age().unwrap_or(info.age);
    ensure!(
        age > 0 && info.age >= age && !info.guid.is_nil(),
        "invalid PDB age or GUID"
    );
    Ok(format!("{}:{age}", info.guid))
}

fn lookup(
    bytes: &[u8],
    offsets: &BTreeSet<u32>,
    budget: &mut usize,
) -> Result<BTreeMap<u32, Value>> {
    let symbols = ContextPdbData::try_from_pdb(PDB::open(Cursor::new(bytes))?)?;
    let context = symbols.make_context()?;
    let mut resolved = BTreeMap::new();
    for &offset in offsets {
        let Some(function) = context.find_frames(offset)? else {
            continue;
        };
        ensure!(
            function.frames.len() <= 128,
            "inline chain exceeds 128 frames"
        );
        let chain:Vec<_>=function.frames.iter().rev().map(|f|
            json!({"reported_name":f.function,"name":f.function.as_deref().map(readable),"file":f.file,
                "line":f.line.filter(|&n|n!=0)})).collect();
        let Some(inner) = chain.last() else { continue };
        let row = json!({"name":inner["name"],"reported_name":inner["reported_name"],"file":inner["file"],"line":inner["line"],
            "start_rva":function.start_rva,"end_rva":function.end_rva,"inline_chain":chain});
        *budget = budget
            .checked_sub(serde_json::to_vec(&row)?.len())
            .context("PDB expansion limit")?;
        resolved.insert(offset, row);
    }
    Ok(resolved)
}

fn guarded<T>(read: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read))
        .map_err(|_| anyhow::anyhow!("malformed PDB"))?
}

pub(crate) fn identity(bytes: &[u8]) -> Result<String> {
    ensure!(bytes.len() <= 32 << 20, "PDB input limit");
    guarded(|| signature(bytes))
}

pub(crate) fn retained(rows: &mut [Value], bytes: &[u8]) -> Result<Value> {
    let build = identity(bytes)?;
    let hash = format!("{:x}", Sha256::digest(bytes));
    let binding = json!({"pdb_inputs":[{"sha256":hash}],"pdb_data":[STANDARD.encode(bytes)]});
    let reports = project(rows, &binding, true);
    let report = &reports[0];
    ensure!(report["reason"].is_null(), "{}", report["reason"]);
    ensure!(
        report["resolved_offsets"].as_u64().is_some_and(|n| n > 0),
        "no matching PDB locations"
    );
    Ok(
        json!({"method":"PDB","build":build,"resolved_offsets":report["resolved_offsets"],
        "basis":"reported PE CodeView GUID, age and relative address","version":1}),
    )
}

/// Only bytes supplied by the capture owner are candidates. The path embedded
/// in a module or stack is never a capability to open another file.
#[cfg(any(windows, test))]
pub(super) fn resolve(rows: &mut [Value], binding: &Value) -> Value {
    project(rows, binding, false)
}

fn mapped(frame: &Value, offset: u32) -> bool {
    matches!((frame["mapping"].as_u64(),frame["address"].as_u64()),
        (Some(load),Some(address)) if address.checked_sub(load) == Some(offset as u64) && frame["generation"].is_u64())
}

fn project(rows: &mut [Value], binding: &Value, preserve: bool) -> Value {
    let mut reports = Vec::new();
    let mut requested = BTreeMap::<&str, BTreeSet<u32>>::new();
    for frame in rows
        .iter()
        .flat_map(|r| r["stack"].as_array().into_iter().flatten())
    {
        if let Some(build) = frame["build"].as_str()
            && let Some(offset) = frame["offset"].as_u64().and_then(|n| u32::try_from(n).ok())
        {
            if preserve && !mapped(frame, offset) {
                continue;
            }
            requested.entry(build).or_default().insert(offset);
        }
    }
    let mut inputs = BTreeMap::new();
    let mut conflicts = BTreeSet::new();
    let mut available = 32usize << 20;
    for (i, meta) in binding["pdb_inputs"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let mut report =
            json!({"sha256":meta["sha256"],"path":meta["path"],"provider":"pdb-addr2line"});
        let input = guarded(|| {
            let encoded = binding["pdb_data"][i]
                .as_str()
                .context("PDB unavailable or exceeds budget")?;
            ensure!(
                encoded.len() <= available.div_ceil(3) * 4,
                "PDB input limit"
            );
            let bytes = STANDARD.decode(encoded)?;
            available = available
                .checked_sub(bytes.len())
                .context("PDB size limit")?;
            ensure!(
                meta["sha256"] == format!("{:x}", Sha256::digest(&bytes)),
                "PDB changed after preparation"
            );
            let build = signature(&bytes)?;
            report["build"] = json!(build);
            ensure!(
                requested.contains_key(build.as_str()),
                "no sampled PE mapping matches PDB GUID and age"
            );
            if let Some((_, prior)) = inputs.get(&build) {
                if prior != &bytes {
                    conflicts.insert(build);
                }
            } else {
                inputs.insert(build, (i, bytes));
            }
            Ok(())
        });
        if let Err(e) = input {
            report["reason"] = json!(e.to_string())
        }
        reports.push(report);
    }
    let mut budget = 16usize << 20;
    let mut mappings = BTreeMap::new();
    for (build, (i, bytes)) in inputs {
        if conflicts.contains(&build) {
            for report in reports.iter_mut().filter(|r| r["build"] == build) {
                report["reason"] = json!("conflicting PDB inputs")
            }
            continue;
        }
        match guarded(|| lookup(&bytes, &requested[build.as_str()], &mut budget)) {
            Ok(values) => {
                reports[i]["resolved_offsets"] = json!(values.len());
                mappings.insert(build, (i, values));
            }
            Err(e) => reports[i]["reason"] = json!(e.to_string()),
        }
    }
    drop(requested);
    for row in rows {
        let Some(stack) = row.get_mut("stack").and_then(Value::as_array_mut) else {
            continue;
        };
        for frame in stack {
            let Some((i, values)) = frame["build"].as_str().and_then(|id| mappings.get(id)) else {
                continue;
            };
            let Some(offset) = frame["offset"].as_u64().and_then(|n| u32::try_from(n).ok()) else {
                continue;
            };
            let Some(fields) = values.get(&offset) else {
                continue;
            };
            if preserve && !mapped(frame, offset) {
                continue;
            }
            let size = serde_json::to_vec(fields).unwrap().len()
                + 256
                + if preserve {
                    serde_json::to_vec(frame).unwrap().len()
                } else {
                    0
                };
            let Some(remaining) = budget.checked_sub(size) else {
                reports[*i]["reason"] = json!("PDB frame budget reached");
                continue;
            };
            budget = remaining;
            if preserve {
                let prior = frame.clone();
                frame["prior_frame"] = prior;
            }
            frame
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            frame["resolution"] = json!("PE CodeView GUID and age");
            frame["pdb_sha256"] = reports[*i]["sha256"].clone();
            frame["id"] = json!([
                frame["generation"],
                fields["start_rva"],
                fields["reported_name"]
            ]);
        }
    }
    Value::Array(reports)
}
