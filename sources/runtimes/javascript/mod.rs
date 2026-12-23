//! A CPU profile belongs to one isolate. Discover workers through the launched
//! runtime's registry and verify its reported identity and content before use.
use crate::stream::original;
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::Path};
pub(crate) mod bun;

/// Node announces creation in the parent even when a worker disables
/// preload inheritance. A child's start can race its parent's notification.
#[derive(Default)]
pub(crate) struct TaskHooks {
    created: BTreeSet<u32>,
    started: BTreeSet<u32>,
}

impl TaskHooks {
    pub(crate) fn observe(&mut self, row: &Value) -> Result<()> {
        let worker = |id: &Value| {
            id.as_str()
                .and_then(|s| s.parse::<u32>().ok())
                .context("missing Node worker id")
        };
        match (row["name"].as_str(), row["kind"].as_str()) {
            (Some("worker_created"), Some("event")) => {
                let link = &row["links"][0];
                let child = worker(&link["to"]["worker"])?;
                ensure!(
                    child > 0 && link["from"]["worker"] == row["worker"],
                    "unbound Node worker"
                );
                self.created.insert(child);
            }
            (Some("async_events"), Some("start")) => {
                let id = worker(&row["worker"])?;
                ensure!(
                    row["producer"] == format!("worker-{id}") && row["context"] == row["producer"],
                    "unbound Node hook"
                );
                self.started.insert(id);
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn finish(&self, offer: &mut Value) -> Result<()> {
        let missing = self.created.difference(&self.started);
        let count = missing.clone().count();
        offer["workers_without_hooks"] =
            json!(missing.take(128).map(u32::to_string).collect::<Vec<_>>());
        offer["omitted_workers_without_hooks"] = json!(count.saturating_sub(128));
        ensure!(
            count == 0,
            "Node worker created without observed async hooks"
        );
        Ok(())
    }
}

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

fn workers(dir: &Path, pid: u32, node: bool) -> Result<BTreeSet<u32>> {
    let (data, truncated) = original(&dir.join("isolates.jsonl"), 64 << 10)?;
    ensure!(!truncated, "isolate registry exceeds budget");
    let mut ids = BTreeSet::new();
    for line in std::str::from_utf8(&data)?.lines() {
        let entry: Value = serde_json::from_str(line)?;
        ensure!(entry["pid"] == pid, "wrong isolate registry PID");
        let id = u32::try_from(entry["worker"].as_u64().context("missing worker id")?)?;
        // Node announces workers in both the parent and the preload.
        let new = ids.insert(id);
        ensure!(node || (id > 0 && new), "ambiguous worker registration");
        ensure!(ids.len() <= 128, "isolate count exceeds limit");
    }
    if !node {
        ids.insert(0);
    }
    ensure!(
        ids.contains(&0) && ids.len() <= 128,
        "invalid main isolate registry"
    );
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

pub(crate) fn profiles(
    id: &str,
    dir: &Path,
    pid: u32,
    modules: Option<&Value>,
    mut emit: impl FnMut(Result<Value>),
) {
    let runtime = id.trim_end_matches(".cpu");
    let engine = if runtime == "bun" {
        "javascriptcore"
    } else {
        "v8"
    };
    let workers = match workers(dir, pid, runtime == "node") {
        Ok(workers) => workers,
        Err(error) => {
            emit(Err(error));
            BTreeSet::from([0])
        }
    };
    let mut remaining = 64 << 20;
    for worker in workers {
        let result = (|| -> Result<()> {
            if runtime == "bun" && worker == 0 {
                let bytes = read(&dir.join("bun.cpuprofile"), &mut remaining, 32 << 20)?;
                let mut bindings =
                    json!({"engine":engine,"runtime":runtime,"pid":pid,"worker":worker});
                if let Some(spec) = modules {
                    match read(&dir.join("bun-bindings.json"), &mut remaining, 16 << 20).and_then(
                        |raw| {
                            let verified = bun::verify(spec, &raw, pid)?;
                            Ok((verified, raw))
                        },
                    ) {
                        Ok((verified, raw)) => {
                            bindings = verified;
                            emit(Ok(
                                json!({"artifact":{"format":"cpuprofile-bindings","base64":STANDARD.encode(raw),"raw_only":true}}),
                            ));
                        }
                        Err(e) => emit(Err(e.context("Bun module bindings unavailable"))),
                    }
                }
                emit(Ok(
                    json!({"artifact":{"format":"cpuprofile","base64":STANDARD.encode(bytes),
                    "bindings":bindings}}),
                ));
                return Ok(());
            }
            let raw = read(
                &dir.join(format!("{worker}.json")),
                &mut remaining,
                16 << 20,
            )?;
            let meta: Value = serde_json::from_slice(&raw)?;
            ensure!(
                meta["runtime"] == runtime
                    && meta["engine"] == engine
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
            let format = if runtime == "bun" {
                "bun-sampling"
            } else {
                "cpuprofile"
            };
            emit(Ok(
                json!({"artifact":{"format":format,"base64":STANDARD.encode(bytes),"bindings":meta}}),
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
    fn an_unknown_or_duplicate_worker_cannot_register_as_the_main_vm() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        for bad in [
            "{\"pid\":12,\"worker\":0}\n",
            "{\"pid\":13,\"worker\":1}\n",
            "{\"pid\":12,\"worker\":1}\n{\"pid\":12,\"worker\":1}\n",
        ] {
            fs::write(dir.join("isolates.jsonl"), bad)?;
            fs::write(dir.join("bun.cpuprofile"), b"main")?;
            let mut out = vec![];
            profiles("bun.cpu", dir, 12, None, |row| out.push(row));
            assert_eq!(out.len(), 2);
            assert!(out[0].is_err());
            assert_eq!(
                out[1].as_ref().unwrap()["artifact"]["bindings"]["worker"],
                0
            );
        }
        Ok(())
    }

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
        profiles("node.cpu", dir, 12, None, |record| out.push(record));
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
