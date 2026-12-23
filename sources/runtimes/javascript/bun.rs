//! An opt-in loader binds the profiler's JSC script IDs to named inputs.
//! Neither a script URL nor a path named in a source map grants read access.
use super::*;

pub(crate) fn select(plan: &Value, binding: &Value) -> Result<Value> {
    let scripts = plan["bun_scripts"]
        .as_array()
        .filter(|p| (1..=32).contains(&p.len()))
        .context("choose 1..32 bun_scripts from inputs")?;
    let inputs = plan["inputs"]
        .as_array()
        .context("bun_scripts requires explicit inputs")?;
    let mut paths = BTreeSet::new();
    let mut modules = vec![];
    for name in scripts {
        let index = inputs
            .iter()
            .position(|p| p == name)
            .context("bun_scripts path missing from inputs")?;
        let item = &binding["inputs"][index];
        let path = Path::new(item["path"].as_str().context("missing Bun input")?);
        ensure!(
            matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("mjs" | "js" | "mts" | "ts")
            ) && paths.insert(path),
            "expected distinct JavaScript or TypeScript modules for bun_scripts"
        );
        modules.push(item);
    }
    let maps = binding["inputs"]
        .as_array()
        .context("missing Bun input bindings")?
        .iter()
        .take(inputs.len())
        .filter(|f| f["path"].as_str().is_some_and(|p| p.ends_with(".map")))
        .collect::<Vec<_>>();
    ensure!(
        maps.len() <= 32
            && modules
                .iter()
                .chain(&maps)
                .try_fold(0u64, |n, file| n.checked_add(file["bytes"].as_u64()?))
                .is_some_and(|n| n <= 4 << 20),
        "Bun loader permits 32 maps and 4 MiB total script and map bytes"
    );
    Ok(
        json!({"modules":modules,"maps":maps,"effect":"Bun preload supplies verified snapshots for the selected modules, appends a script ID probe in memory, temporarily changes Error.prepareStackTrace, and retains source and matching maps. Main VM only. May change behavior and timing."}),
    )
}

pub(crate) fn prepare(spec: &Value, dir: &Path, args: &mut Vec<String>) -> Result<()> {
    let mut data = spec.clone();
    for key in ["modules", "maps"] {
        for item in data[key]
            .as_array_mut()
            .context("missing Bun loader binding")?
        {
            let path = Path::new(item["path"].as_str().context("missing Bun script path")?);
            let (bytes, more) = original(path, 4 << 20)?;
            ensure!(
                !more && item["sha256"] == format!("{:x}", Sha256::digest(&bytes)),
                "Bun module or map changed"
            );
            item["source"] = json!(std::str::from_utf8(&bytes)?);
        }
    }
    let preload = dir.join("bind-bun.cjs");
    let literal = serde_json::to_string(&serde_json::to_string(&data)?)?;
    fs::write(
        &preload,
        format!(
            "'use strict';\nconst inputs=JSON.parse({literal});\n{}",
            include_str!("bun.cjs")
        ),
    )?;
    args.insert(0, format!("--preload={}", preload.display()));
    Ok(())
}

pub(super) fn verify(spec: &Value, data: &[u8], pid: u32) -> Result<Value> {
    let info: Value = serde_json::from_slice(data)?;
    ensure!(
        info["pid"] == pid
            && info["worker"] == 0
            && info["runtime"] == "bun"
            && info["engine"] == "javascriptcore",
        "Bun loader identity mismatch"
    );
    let mut seen = BTreeSet::new();
    let mut identities = BTreeSet::new();
    for record in info["scripts"]
        .as_array()
        .context("missing Bun script IDs")?
    {
        let source = record["source"].as_str().context("missing Bun source")?;
        let hash = format!("{:x}", Sha256::digest(source));
        let file = record["loader_file"]
            .as_str()
            .context("missing Bun script path")?;
        ensure!(
            record["sha256"] == hash
                && record["input_sha256"] == hash
                && record.get("typescript_file").is_none()
                && record["scriptId"]
                    .as_str()
                    .and_then(|s| s.parse::<u64>().ok())
                    .is_some_and(|n| n > 0 && identities.insert(n))
                && info["module_status"]
                    .as_array()
                    .is_some_and(|records| records.iter().any(|r| r["path"] == file
                        && r["sha256"] == hash
                        && r["loads"] == 1
                        && r["markers"] == 1
                        && r["scriptId"] == record["scriptId"]))
                && seen.insert(file)
                && spec["modules"].as_array().is_some_and(|files| files
                    .iter()
                    .any(|f| f["path"] == file && f["sha256"] == hash)),
            "unverified Bun module"
        );
        if let Some(map) = record.get("map") {
            let hash = format!(
                "{:x}",
                Sha256::digest(map.as_str().context("invalid Bun map")?)
            );
            ensure!(
                record["map_sha256"] == hash
                    && spec["maps"]
                        .as_array()
                        .is_some_and(|maps| maps.iter().any(|m| m["sha256"] == hash)),
                "unverified Bun source map"
            );
        }
    }
    Ok(info)
}
