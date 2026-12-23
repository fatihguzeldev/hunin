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

// Startup settings and export filters must agree. JFR still records the other
// profile-template events in the native file. Only selected events are printed.
const JFR_DEFAULT: &str = "jdk.ExecutionSample,jdk.NativeMethodSample,jdk.ObjectAllocationSample,jdk.ThreadAllocationStatistics,jdk.GarbageCollection,jdk.GCHeapSummary,jdk.GCPhasePause,jdk.GCPhaseConcurrent,jdk.Compilation,jdk.Deoptimization,jdk.ThreadStart,jdk.ThreadEnd,jdk.JavaMonitorEnter,jdk.JavaMonitorWait,jdk.ThreadPark,jdk.ThreadSleep,jdk.FileRead,jdk.FileWrite,jdk.SocketRead,jdk.SocketWrite,jdk.DataLoss,jdk.Shutdown";
pub(in crate::sources) fn jfr_defaults() -> Value {
    json!(JFR_DEFAULT.split(',').collect::<Vec<_>>())
}

pub(in crate::sources) fn clr_defaults() -> Value {
    json!([
        {"name":"Microsoft-DotNETCore-SampleProfiler","keywords":"0xF00000000000","level":4},
        {"name":"Microsoft-Windows-DotNETRuntime","keywords":"0x100003801D","level":4}
    ])
}

fn selection<'a>(plan: &'a Value, key: &str, tool: &str) -> Result<&'a [Value]> {
    let Some(items) = plan.get(key) else {
        return Ok(&[]);
    };
    ensure!(plan.get(tool).is_some(), "{key} requires {tool}");
    let items = items
        .as_array()
        .filter(|a| (1..=64).contains(&a.len()))
        .with_context(|| format!("{key} needs 1 to 64 entries"))?;
    Ok(items)
}

pub(super) fn jfr_settings(plan: &Value) -> Result<(String, String)> {
    if plan["jfr_events"] == "recorded" {
        ensure!(
            plan.get("jfr_tool").is_some(),
            "jfr_events requires jfr_tool"
        );
        // Use the profile template unchanged, and omit the print filter.
        return Ok((String::new(), String::new()));
    }
    let selected = selection(plan, "jfr_events", "jfr_tool")?;
    if selected.is_empty() {
        return Ok((JFR_DEFAULT.into(), String::new()));
    }
    let mut names = vec![];
    let mut settings = String::new();
    for value in selected {
        let name = if let Some(fields) = value.as_object() {
            ensure!(
                fields.keys().all(|key| matches!(
                    key.as_str(),
                    "name" | "threshold_ns" | "period_ns" | "stackTrace"
                )) && !(fields.contains_key("threshold_ns") && fields.contains_key("period_ns")),
                "invalid JFR event settings"
            );
            value["name"].as_str()
        } else {
            value.as_str()
        }
        .context("expected JFR event name")?;
        ensure!(
            (1..=200).contains(&name.len())
                && name.contains('.')
                && name.split('.').all(|part| !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))),
            "expected exact JFR event name"
        );
        ensure!(!names.contains(&name), "duplicate JFR event");
        names.push(name);
        settings.push_str(&format!(",{name}#enabled=true"));
        if let Some(period) = value.get("period_ns") {
            let ns = period
                .as_i64()
                .filter(|n| *n > 0)
                .context("expected positive JFR period_ns")?;
            let setting = if name == "jdk.CPUTimeSample" {
                "throttle"
            } else {
                "period"
            };
            settings.push_str(&format!(",{name}#{setting}={ns}ns"));
        } else if let Some(threshold) = value.get("threshold_ns") {
            let ns = threshold
                .as_i64()
                .filter(|n| *n >= 0)
                .context("expected nonnegative JFR threshold_ns")?;
            settings.push_str(&format!(",{name}#threshold={ns}ns"));
        } else if matches!(
            name,
            "jdk.Compilation"
                | "jdk.JavaMonitorEnter"
                | "jdk.JavaMonitorWait"
                | "jdk.ThreadPark"
                | "jdk.VirtualThreadPinned"
                | "jdk.ThreadSleep"
                | "jdk.FileRead"
                | "jdk.FileWrite"
                | "jdk.SocketRead"
                | "jdk.SocketWrite"
                | "jdk.ClassLoad"
                | "jdk.ClassDefine"
        ) {
            settings.push_str(&format!(",{name}#threshold=0ms"));
        }
        if let Some(trace) = value.get("stackTrace") {
            let enabled = trace.as_bool().context("expected boolean JFR stackTrace")?;
            settings.push_str(&format!(",{name}#stackTrace={enabled}"));
        }
    }
    if names.contains(&"jdk.CPUTimeSample") && !names.contains(&"jdk.CPUTimeSamplesLost") {
        names.push("jdk.CPUTimeSamplesLost");
        settings.push_str(",jdk.CPUTimeSamplesLost#enabled=true");
    }
    for marker in ["jdk.DataLoss", "jdk.Shutdown"] {
        if !names.contains(&marker) {
            names.push(marker);
        }
    }
    Ok((names.join(","), settings))
}

pub(super) fn eventpipe_config(plan: &Value) -> Result<String> {
    let providers = selection(plan, "eventpipe_providers", "eventpipe_tool")?;
    let defaults;
    let providers = if providers.is_empty() {
        defaults = clr_defaults();
        defaults.as_array().expect("default EventPipe providers")
    } else {
        providers
    };
    let mut names = std::collections::BTreeSet::new();
    let mut config = vec![];
    for item in providers {
        ensure!(
            item.as_object().is_some_and(|o| o.len() == 3),
            "expected provider name, keywords and level"
        );
        let name = item["name"]
            .as_str()
            .context("missing EventPipe provider name")?;
        ensure!(
            (1..=200).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')),
            "invalid EventPipe provider name"
        );
        ensure!(names.insert(name), "duplicate EventPipe provider");
        let hex = item["keywords"]
            .as_str()
            .and_then(|s| s.strip_prefix("0x"))
            .filter(|h| (1..=16).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .context("expected 0x-prefixed 64-bit EventPipe keywords")?;
        let level = item["level"]
            .as_u64()
            .filter(|n| (1..=5).contains(n))
            .context("expected EventPipe level from 1 to 5")?;
        config.push(format!("{name}:0x{hex}:{level}"));
    }
    Ok(config.join(","))
}

// A .NET apphost executable can remain unchanged across converter rebuilds.
fn sidecars(path: &Path, format: &str) -> Result<Vec<Value>> {
    let mut bound = vec![];
    if format == "eventpipe-json" {
        for file in [
            path.with_extension("dll"),
            path.with_extension("runtimeconfig.json"),
            path.with_extension("deps.json"),
            path.with_file_name("Microsoft.Diagnostics.Tracing.TraceEvent.dll"),
            path.with_file_name("Microsoft.Diagnostics.FastSerialization.dll"),
        ] {
            if file.try_exists()? {
                bound.push(file_binding(&file)?);
            }
        }
    }
    Ok(bound)
}

pub(crate) fn conversion(id: &str, plan: &Value, cwd: &Path) -> Result<Option<Value>> {
    let (key, mut args, filename, format, settings) = match id {
        "hotspot.jfr" => {
            if let Some(metadata) = plan.get("jfr_metadata") {
                ensure!(metadata.is_boolean(), "jfr_metadata expects a boolean");
                ensure!(
                    metadata == false || plan.get("jfr_tool").is_some(),
                    "jfr_metadata requires jfr_tool"
                );
            }
            let (events, extra) = jfr_settings(plan)?;
            let mut args = vec!["print", "--json"];
            if !events.is_empty() {
                args.extend(["--events", &events]);
            }
            args.extend(["--stack-depth", "4096", "input.jfr"]);
            (
                "jfr_tool",
                json!(args),
                "input.jfr",
                "jfr-json",
                format!("settings=profile,dumponexit=true{extra}"),
            )
        }
        "coreclr.eventpipe" => (
            "eventpipe_tool",
            json!(["input.nettrace", "output.json"]),
            "input.nettrace",
            "eventpipe-json",
            eventpipe_config(plan)?,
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
    let sidecars = sidecars(Path::new(tool["path"].as_str().unwrap()), format)?;
    let mut symbols = vec![];
    if format == "eventpipe-json" {
        let mut bytes = 0;
        for input in plan["inputs"].as_array().into_iter().flatten() {
            let file = cwd.join(input.as_str().context("invalid input path")?);
            if file
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pdb"))
            {
                let binding = file_binding(&file)?;
                bytes += binding["bytes"].as_u64().unwrap();
                ensure!(
                    symbols.len() < 64 && bytes <= 64 * 1024 * 1024,
                    "too many or oversized PDB inputs"
                );
                let copy = format!("symbols-{}.pdb", symbols.len());
                args.as_array_mut().unwrap().push(json!(copy));
                symbols.push(binding);
            }
        }
    }
    let mut conversion = json!({"tool":tool,"symbols":symbols,"sidecars":sidecars,"startup_settings":settings,"args":args,"input":filename,"format":format,"timeout_ms":15000,"effect":"one post-exit conversion in an isolated working directory"});
    if format == "jfr-json" {
        // A target may close its startup recording before entering the workload.
        // That still produces a valid JFR file and a successful jfr print.
        conversion["bindings"] = json!({"required_event":"jdk.Shutdown"});
        if plan["jfr_metadata"] == true {
            let mut metadata = conversion.clone();
            metadata.as_object_mut().unwrap().remove("bindings");
            metadata["args"] = json!(["metadata", "input.jfr"]);
            metadata["format"] = json!("jfr-metadata");
            conversion["metadata"] = metadata;
            conversion["effect"] = json!(
                "two post-exit conversions in separate working directories: print events and list recorded definitions"
            );
        }
    }
    Ok(Some(conversion))
}
pub(crate) fn convert(spec: &Value, input: &[u8]) -> Result<Vec<u8>> {
    let path = Path::new(spec["tool"]["path"].as_str().context("missing converter")?);
    ensure!(
        file_binding(path)? == spec["tool"]
            && json!(sidecars(
                path,
                spec["format"].as_str().context("missing converter kind")?
            )?) == spec["sidecars"],
        "conversion executable changed"
    );
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    fs::write(dir.join(spec["input"].as_str().unwrap()), input)?;
    let out = dir.join("output.json");
    let stdout = if spec["format"] == "jfr-json" || spec["format"] == "jfr-metadata" {
        Stdio::from(fs::File::create_new(&out)?)
    } else {
        Stdio::null()
    };
    let mut command = Command::new(path);
    if spec["format"] == "eventpipe-json" {
        for (i, binding) in spec["symbols"]
            .as_array()
            .context("missing PDB inputs")?
            .iter()
            .enumerate()
        {
            let file = Path::new(binding["path"].as_str().context("missing PDB path")?);
            let (bytes, truncated) = original(file, 64 * 1024 * 1024)?;
            let copy = dir.join(format!("symbols-{i}.pdb"));
            fs::write(&copy, bytes)?;
            ensure!(
                !truncated && file_binding(&copy)?["sha256"] == binding["sha256"],
                "PDB input changed"
            );
        }
        command.env(
            "HUNIN_EVENTPIPE_PROVIDERS",
            spec["startup_settings"]
                .as_str()
                .context("missing provider config")?,
        );
    }
    let mut child = command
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jfr_metadata_requires_explicit_postprocessing() {
        let path = std::env::current_exe().unwrap();
        let cwd = Path::new(".");
        let mut plan = json!({"jfr_tool":path});
        let reviewed = conversion("hotspot.jfr", &plan, cwd).unwrap().unwrap();
        assert!(reviewed.get("metadata").is_none());
        plan["jfr_metadata"] = json!(true);
        plan["jfr_events"] = json!("recorded");
        let reviewed = conversion("hotspot.jfr", &plan, cwd).unwrap().unwrap();
        assert_eq!(reviewed["metadata"]["tool"], reviewed["tool"]);
        assert_eq!(
            reviewed["metadata"]["args"],
            json!(["metadata", "input.jfr"])
        );
        assert_eq!(
            reviewed["args"],
            json!(["print", "--json", "--stack-depth", "4096", "input.jfr"])
        );
        assert_eq!(
            reviewed["startup_settings"],
            "settings=profile,dumponexit=true"
        );
        for bad in [
            json!({"jfr_metadata":true}),
            json!({"jfr_events":"recorded"}),
            json!({"jfr_tool":path,"jfr_metadata":"true"}),
        ] {
            assert!(conversion("hotspot.jfr", &bad, cwd).is_err());
        }
    }

    #[test]
    fn exact_jfr_selection_keeps_loss_and_rejects_startup_injection() {
        let mut plan = json!({"jfr_events":["jdk.FileRead","jdk.ExecutionSample"]});
        assert!(jfr_settings(&plan).is_err());
        plan["jfr_tool"] = json!("jfr");
        let (events, settings) = jfr_settings(&plan).unwrap();
        assert_eq!(
            events,
            "jdk.FileRead,jdk.ExecutionSample,jdk.DataLoss,jdk.Shutdown"
        );
        assert!(settings.contains("jdk.FileRead#threshold=0ms"));
        plan["jfr_events"] = json!([{"name":"jdk.FileRead","threshold_ns":75,"stackTrace":false},{"name":"custom.Clock","period_ns":3000}]);
        let (_, settings) = jfr_settings(&plan).unwrap();
        assert!(settings.contains("jdk.FileRead#threshold=75ns,jdk.FileRead#stackTrace=false"));
        assert!(!settings.contains("threshold=0ms"));
        assert!(settings.contains("custom.Clock#period=3000ns"));
        plan["jfr_events"] = json!([{"name":"jdk.CPUTimeSample","period_ns":2000000}]);
        let (events, settings) = jfr_settings(&plan).unwrap();
        assert_eq!(
            events,
            "jdk.CPUTimeSample,jdk.CPUTimeSamplesLost,jdk.DataLoss,jdk.Shutdown"
        );
        assert!(settings.contains("jdk.CPUTimeSample#throttle=2000000ns"));
        assert!(settings.contains("jdk.CPUTimeSamplesLost#enabled=true"));
        for invalid in [
            json!([{"name":"jdk.FileRead","stackTrace":"true,filename=other"}]),
            json!([{"name":"jdk.FileRead","threshold_ns":-1}]),
            json!([{"name":"jdk.FileRead","threshold_ns":1,"period_ns":12}]),
            json!([{"name":"jdk.ExecutionSample","period_ns":0}]),
            json!([{"name":"jdk.ExecutionSample","period_ns":1.5}]),
            json!([{"name":"jdk.ExecutionSample","period":7}]),
            json!([{"name":"jdk.ExecutionSample"},"jdk.ExecutionSample"]),
            json!(["jdk.FileRead,filename=other"]),
            json!(["jdk.*"]),
            json!(["jdk.ThreadSleep", "jdk.ThreadSleep"]),
            json!([]),
        ] {
            plan["jfr_events"] = invalid;
            assert!(jfr_settings(&plan).is_err());
        }
    }

    #[test]
    fn clr_selection_binds_tools_and_keywords() {
        assert_eq!(
            eventpipe_config(&json!({})).unwrap(),
            "Microsoft-DotNETCore-SampleProfiler:0xF00000000000:4,Microsoft-Windows-DotNETRuntime:0x100003801D:4"
        );
        let mut plan = json!({"eventpipe_providers":[{"name":"System.Threading.Tasks.TplEventSource","level":5,"keywords":"0xFFFFFFFFFFFFFFFF"}]});
        assert!(eventpipe_config(&plan).is_err());
        plan["eventpipe_tool"] = json!("TraceExport");
        assert_eq!(
            eventpipe_config(&plan).unwrap(),
            "System.Threading.Tasks.TplEventSource:0xFFFFFFFFFFFFFFFF:5"
        );
        for (key, value) in [
            ("name", json!("a,b")),
            ("keywords", json!("0x00000000000000000")),
            ("level", json!(6)),
            ("other", json!("arg")),
        ] {
            let mut invalid = plan.clone();
            invalid["eventpipe_providers"][0][key] = value;
            assert!(eventpipe_config(&invalid).is_err());
        }
    }

    #[test]
    fn changed_managed_dependencies_prevent_conversion() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("TraceExport");
        fs::write(&tool, b"apphost").unwrap();
        let dll = tool.with_extension("dll");
        fs::write(&dll, b"original").unwrap();
        fs::write(dir.path().join("app.pdb"), b"sample").unwrap();
        let spec = conversion(
            "coreclr.eventpipe",
            &json!({"eventpipe_tool":tool,"inputs":["app.pdb"]}),
            dir.path(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(spec["args"][2], "symbols-0.pdb");
        fs::write(&dll, b"changed").unwrap();
        assert!(
            convert(&spec, b"")
                .unwrap_err()
                .to_string()
                .contains("changed")
        );
    }
}
