mod header;
mod launch;
mod schema;

pub(crate) use launch::php_path;
pub use launch::prepare;
pub use schema::schemas;

use crate::profile::Index;
use crate::{Error, Extraction, Limits, Result, record};
use serde_json::json;
use std::io::{BufRead, Read};

pub fn extract(bytes: &[u8], subject: &str, limits: Limits) -> Result<Extraction> {
    if bytes.len() > limits.max_input_bytes {
        return Err(Error("xdebug input exceeds byte budget".into()));
    }
    extract_reader(bytes, subject, limits, None)
}

pub(crate) fn extract_reader(
    mut reader: impl BufRead,
    subject: &str,
    limits: Limits,
    area: Option<&std::path::Path>,
) -> Result<Extraction> {
    let mut extraction = Extraction::new(
        limits,
        json!({"format":"xdebug-cachegrind-v1","cost_clock":"aggregate elapsed costs; no per-entry timestamps","memory_scope":"Zend allocation cost, not resident memory"}),
    );
    extraction.schemas = schemas();
    if let Some(area) = area {
        extraction.enable_spill(area)?;
    }
    let files = Index::new(area)?;
    let functions = Index::new(area)?;
    let mut header = header::Header::default();
    let mut file = None;
    let mut function = None;
    let mut callee_file = None;
    let mut callee_function = None;
    let mut pending = None;
    let mut caller_cost = None;
    let mut buffer = String::new();
    for index in 0usize.. {
        buffer.clear();
        let size = reader
            .by_ref()
            .take((limits.max_string_bytes as u64).saturating_add(2))
            .read_line(&mut buffer)
            .map_err(|e| Error(format!("xdebug profile read failed: {e}")))?;
        if size == 0 {
            break;
        }
        let line = buffer.strip_suffix('\n').unwrap_or(&buffer);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.len() > limits.max_string_bytes {
            return Err(Error(format!(
                "xdebug line {} exceeds string budget",
                index + 1
            )));
        }
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if header.ended() {
            return Err(Error("xdebug data follows the final summary".into()));
        }
        if pending.is_some() && line.contains('=') {
            return Err(Error(
                "xdebug directive interrupts a pending call cost".into(),
            ));
        }
        if let Some((key, value)) = line.split_once(": ")
            && !key.contains('=')
        {
            if pending.is_some() {
                return Err(Error("xdebug header interrupts a pending call cost".into()));
            }
            header.read(key, value)?;
            continue;
        }
        if let Some(value) = line.strip_prefix("fl=") {
            file = Some(resolve_name(
                value,
                &files,
                "xdebug.file",
                subject,
                &mut extraction,
            )?);
            function = None;
            callee_file = None;
            callee_function = None;
            caller_cost = None;
            continue;
        }
        if let Some(value) = line.strip_prefix("fn=") {
            function = Some(resolve_name(
                value,
                &functions,
                "xdebug.function",
                subject,
                &mut extraction,
            )?);
            callee_file = None;
            callee_function = None;
            caller_cost = None;
            continue;
        }
        if let Some(value) = line
            .strip_prefix("cfl=")
            .or_else(|| line.strip_prefix("cfi="))
        {
            callee_file = Some(resolve_name(
                value,
                &files,
                "xdebug.file",
                subject,
                &mut extraction,
            )?);
            continue;
        }
        if let Some(value) = line.strip_prefix("cfn=") {
            callee_function = Some(resolve_name(
                value,
                &functions,
                "xdebug.function",
                subject,
                &mut extraction,
            )?);
            continue;
        }
        if let Some(value) = line.strip_prefix("calls=") {
            let mut values = header::numbers(value);
            let count = values
                .next()
                .transpose()?
                .ok_or_else(|| Error("xdebug call count is absent".into()))?;
            let target_positions = values.collect::<Result<Vec<_>>>()?;
            if target_positions.is_empty() {
                return Err(Error("xdebug call target positions are absent".into()));
            }
            pending = Some((count, target_positions));
            continue;
        }
        let (position, time, memory) = header.cost(line, index + 1)?;
        let (file, function) = (
            file.as_ref()
                .ok_or_else(|| Error("xdebug cost has no file".into()))?,
            function
                .as_ref()
                .ok_or_else(|| Error("xdebug cost has no function".into()))?,
        );
        let mut observed = if let Some((calls, target_positions)) = pending.take() {
            let callee = callee_function
                .as_ref()
                .ok_or_else(|| Error("xdebug call has no callee function".into()))?;
            let caller = caller_cost
                .as_ref()
                .ok_or_else(|| Error("xdebug call has no preceding self cost".into()))?;
            let mut call = record(
                format!("call:{}", index + 1),
                "xdebug.call",
                subject,
                json!({
                    "caller_file": file,
                    "caller_function": function,
                    "caller_cost": caller,
                    "callee_file": callee_file.as_ref().unwrap_or(file),
                    "callee_function": callee,
                    "line": position,
                    "calls": calls,
                    "target_positions": target_positions,
                    "time_10ns": time,
                    "memory_bytes": memory,
                }),
            );
            call.function = Some(callee.clone());
            call
        } else {
            let mut cost = record(
                format!("cost:{}", index + 1),
                "xdebug.cost",
                subject,
                json!({
                    "file": file,
                    "function": function,
                    "line": position,
                    "time_10ns": time,
                    "memory_bytes": memory,
                }),
            );
            caller_cost = Some(cost.id.clone());
            cost.function = Some(function.clone());
            cost
        };
        observed.location = Some(format!("{file}:{position}"));
        extraction.push(observed)?;
    }
    header.finish(subject, &mut extraction)?;
    Ok(extraction)
}

fn resolve_name(
    value: &str,
    names: &Index<String>,
    kind: &str,
    subject: &str,
    extraction: &mut Extraction,
) -> Result<String> {
    if let Some(value) = value.strip_prefix('(') {
        let (id, tail) = value
            .split_once(')')
            .ok_or_else(|| Error("malformed compressed xdebug name".into()))?;
        let id: u64 = id
            .parse()
            .map_err(|_| Error("invalid xdebug name identity".into()))?;
        if tail.is_empty() {
            return names
                .get(id)?
                .ok_or_else(|| Error(format!("unresolved xdebug name identity {id}")));
        }
        let name = tail
            .strip_prefix(' ')
            .filter(|name| !name.is_empty())
            .ok_or_else(|| Error("empty xdebug name".into()))?;
        if let Some(old) = names.get(id)? {
            if old != name {
                return Err(Error(format!("conflicting xdebug name identity {id}")));
            }
            return Ok(name.into());
        }
        names.insert(id, name.into())?;
        extraction.push(record(
            format!("{kind}:{id}"),
            kind,
            subject,
            json!({"id":id,"name":name}),
        ))?;
        Ok(name.into())
    } else if value.is_empty() {
        Err(Error("empty xdebug name".into()))
    } else {
        Ok(value.into())
    }
}
