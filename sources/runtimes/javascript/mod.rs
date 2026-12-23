//! A V8 profile belongs to one isolate. Discover workers through the launched
//! runtime's registry and verify its reported identity and content before use.
use crate::stream::original;
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::Path};

// Deno can remove only the trailing inline map before V8 sees a JS module.
// Require an exact hash of that prefix, including its final newline.
fn stripped_map(data: &[u8]) -> Option<Value> {
    let code = std::str::from_utf8(data).ok()?;
    let index = code.rfind("\n//# sourceMappingURL=data:application/json;")? + 1;
    let uri = code[index..].strip_prefix("//# sourceMappingURL=data:application/json;")?;
    let base64 = uri
        .strip_prefix("charset=utf-8;")
        .unwrap_or(uri)
        .strip_prefix("base64,")?;
    let bytes = STANDARD.decode(base64.trim_end()).ok()?;
    Some(
        json!({"sha256":format!("{:x}",Sha256::digest(&data[..index])),
        "map":std::str::from_utf8(&bytes).ok()?, "map_sha256":format!("{:x}",Sha256::digest(&bytes))}),
    )
}

pub(super) fn tasks(id: &str, dir: &Path, args: &mut Vec<String>) -> Result<()> {
    let (name, header) = if id == "node.tasks" {
        ("tasks.cjs", include_str!("tasks.cjs"))
    } else {
        ("tasks.mjs", include_str!("tasks.mjs"))
    };
    let path = dir.join(name);
    fs::write(&path, format!("{header}\n{}", include_str!("tasks.js")))?;
    preload(id, &path, args);
    Ok(())
}

fn preload(id: &str, path: &Path, args: &mut Vec<String>) {
    if id.starts_with("node.") {
        args.insert(0, format!("--require={}", path.display()));
    } else {
        args.splice(1..1, ["--preload".into(), path.display().to_string()]);
    }
}

pub(super) fn prepare(
    id: &str,
    dir: &Path,
    args: &mut Vec<String>,
    binding: &Value,
    count: usize,
) -> Result<()> {
    let mut inputs = vec![];
    let mut remaining = 4u64 << 20;
    let mut inline_budget = 4u64 << 20;
    for file in binding["inputs"]
        .as_array()
        .context("missing inputs")?
        .iter()
        .take(count)
    {
        let path = Path::new(file["path"].as_str().context("invalid script path")?);
        let mut item = file.clone();
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("cts" | "mts" | "ts")
                if id == "node.cpu"
                    && file["bytes"].as_u64().is_some_and(|n| n <= inline_budget) =>
            {
                let (bytes, truncated) = original(path, inline_budget)?;
                ensure!(
                    !truncated && file["sha256"] == format!("{:x}", Sha256::digest(&bytes)),
                    "changed TypeScript input"
                );
                inline_budget -= bytes.len() as u64;
                item["typescript"] = json!(std::str::from_utf8(&bytes)?);
            }
            Some("map") => {
                let (map, truncated) = original(path, remaining)?;
                ensure!(
                    !truncated && file["sha256"] == format!("{:x}", Sha256::digest(&map)),
                    "changed maps or map budget exceeded"
                );
                remaining -= map.len() as u64;
                item["map"] = json!(std::str::from_utf8(&map)?);
            }
            Some("cjs" | "mjs" | "js")
                if id == "deno.cpu"
                    && file["bytes"].as_u64().is_some_and(|n| n <= inline_budget) =>
            {
                let (bytes, truncated) = original(path, inline_budget)?;
                ensure!(
                    !truncated && file["sha256"] == format!("{:x}", Sha256::digest(&bytes)),
                    "changed JavaScript input"
                );
                inline_budget -= bytes.len() as u64;
                if let Some(inline) = stripped_map(&bytes) {
                    item["inline"] = inline;
                }
            }
            Some("cjs" | "mjs" | "js" | "cts" | "mts" | "ts") => {}
            _ => continue,
        }
        inputs.push(item);
    }
    let (name, script) = if id == "node.cpu" {
        ("profile.cjs", include_str!("node.cjs"))
    } else {
        ("profile.mjs", include_str!("deno.mjs"))
    };
    let path = dir.join(name);
    let data = serde_json::to_string(&inputs)?;
    fs::write(
        &path,
        format!(
            "'use strict';\nconst inputs = JSON.parse({});\n{}\n{}",
            serde_json::to_string(&data)?,
            include_str!("profile.js"),
            script
        ),
    )?;
    preload(id, &path, args);
    Ok(())
}

fn workers(dir: &Path, pid: u32) -> Result<BTreeSet<u32>> {
    let (data, truncated) = original(&dir.join("isolates.jsonl"), 64 << 10)?;
    ensure!(!truncated, "isolate registry exceeds budget");
    let mut ids = BTreeSet::new();
    for line in std::str::from_utf8(&data)?.lines() {
        let entry: Value = serde_json::from_str(line)?;
        ensure!(entry["pid"] == pid, "wrong isolate registry PID");
        let id = u32::try_from(entry["worker"].as_u64().context("missing worker id")?)?;
        ids.insert(id);
        ensure!(ids.len() <= 128, "isolate count exceeds limit");
    }
    ensure!(ids.contains(&0), "missing main isolate");
    Ok(ids)
}

fn read(path: &Path, remaining: &mut u64, max: u64) -> Result<Vec<u8>> {
    let (bytes, truncated) = original(path, max.min(*remaining))?;
    ensure!(
        !truncated && !bytes.is_empty(),
        "missing or oversized isolate data"
    );
    *remaining -= bytes.len() as u64;
    Ok(bytes)
}

pub(crate) fn profiles(id: &str, dir: &Path, pid: u32, mut emit: impl FnMut(Result<Value>)) {
    let (runtime, workers) = if id == "node.cpu" {
        match workers(dir, pid) {
            Ok(workers) => ("node", workers),
            Err(error) => {
                emit(Err(error));
                ("node", BTreeSet::from([0]))
            }
        }
    } else {
        ("deno", BTreeSet::from([0]))
    };
    let mut remaining = 64 << 20;
    for worker in workers {
        let result = (|| -> Result<()> {
            let raw = read(
                &dir.join(format!("{worker}.json")),
                &mut remaining,
                16 << 20,
            )?;
            let meta: Value = serde_json::from_slice(&raw)?;
            ensure!(
                meta["runtime"] == runtime
                    && meta["engine"] == "v8"
                    && meta["pid"] == pid
                    && meta["worker"] == worker,
                "wrong profile identity"
            );
            let bytes = read(
                &dir.join(format!("{worker}.cpuprofile")),
                &mut remaining,
                32 << 20,
            )?;
            ensure!(
                meta["sha256"] == format!("{:x}", Sha256::digest(&bytes)),
                "profile digest mismatch"
            );
            emit(Ok(
                json!({"artifact":{"format":"cpuprofile","base64":STANDARD.encode(bytes),"bindings":meta}}),
            ));
            emit(Ok(
                json!({"artifact":{"format":"cpuprofile-bindings","base64":STANDARD.encode(raw),"raw_only":true}}),
            ));
            Ok(())
        })();
        if let Err(error) = result {
            emit(Err(error.context(format!(
                "{runtime} worker {worker} profile unavailable"
            ))));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_foreign_or_unfinished_worker_cannot_replace_the_main_profile() -> Result<()> {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(
            dir.join("isolates.jsonl"),
            b"{\"pid\":12,\"worker\":0}\n{\"pid\":12,\"worker\":1}\n{\"pid\":12,\"worker\":2}\n",
        )?;
        for (pid, worker) in [(12, 0), (99, 1), (12, 3)] {
            let data = format!("profile {worker}");
            let meta = json!({"runtime":"node","engine":"v8","pid":pid,"worker":worker,"sha256":format!("{:x}",Sha256::digest(&data))});
            fs::write(dir.join(format!("{worker}.json")), meta.to_string())?;
            fs::write(dir.join(format!("{worker}.cpuprofile")), data)?;
        }
        let mut out = vec![];
        profiles("node.cpu", dir, 12, |record| out.push(record));
        assert_eq!(out.len(), 4);
        assert_eq!(
            out[0].as_ref().unwrap()["artifact"]["bindings"]["worker"],
            0
        );
        assert!(out[1].as_ref().unwrap()["artifact"]["raw_only"] == true);
        assert!(out[2].is_err() && out[3].is_err());
        Ok(())
    }
}
