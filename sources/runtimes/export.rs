// Conversion is an authorized capture effect. Reopening retained rows never
// consults the measured program or runs either vendor tool.
use crate::{plan::file_binding, stream::original};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(crate) fn conversion(id: &str, plan: &Value, cwd: &Path) -> Result<Option<Value>> {
    let (key, args, filename, format) = match id {
        "hotspot.jfr" => (
            "jfr_tool",
            json!([
                "print",
                "--json",
                "--events",
                "jdk.ExecutionSample,jdk.NativeMethodSample,jdk.DataLoss",
                "--stack-depth",
                "4096",
                "input.jfr"
            ]),
            "input.jfr",
            "jfr-json",
        ),
        "coreclr.eventpipe" => (
            "eventpipe_tool",
            json!(["input.nettrace", "output.json"]),
            "input.nettrace",
            "eventpipe-json",
        ),
        _ => return Ok(None),
    };
    let Some(setting) = plan.get(key) else {
        return Ok(None);
    };
    let path = cwd.join(
        setting
            .as_str()
            .context("expected converter executable path")?,
    );
    let tool = file_binding(&path)?;
    Ok(Some(
        json!({"tool":tool,"args":args,"input":filename,"format":format,"timeout_ms":15000,"effect":"one post-exit conversion in an isolated working directory"}),
    ))
}
pub(crate) fn convert(spec: &Value, input: &[u8]) -> Result<Vec<u8>> {
    let path = Path::new(spec["tool"]["path"].as_str().context("missing converter")?);
    ensure!(
        file_binding(path)? == spec["tool"],
        "conversion executable changed"
    );
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    fs::write(dir.join(spec["input"].as_str().unwrap()), input)?;
    let out = dir.join("output.json");
    let stdout = if spec["format"] == "jfr-json" {
        Stdio::from(fs::File::create_new(&out)?)
    } else {
        Stdio::null()
    };
    let mut child = Command::new(path)
        .current_dir(dir)
        .args(
            spec["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap()),
        )
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(fs::File::create_new(dir.join("stderr"))?)
        .spawn()?;
    let start = Instant::now();
    while child.try_wait()?.is_none() {
        if start.elapsed().as_millis() > 15000
            || fs::metadata(&out).is_ok_and(|m| m.len() > 64 * 1024 * 1024)
        {
            child.kill()?;
            child.wait()?;
            bail!("converter exceeded time or output limit")
        }
        thread::sleep(Duration::from_millis(10));
    }
    let status = child.wait()?;
    ensure!(status.success(), "converter failed: {status}");
    let (bytes, truncated) = original(&out, 64 * 1024 * 1024)?;
    ensure!(
        !truncated && !bytes.is_empty(),
        "empty or oversized conversion"
    );
    Ok(bytes)
}
