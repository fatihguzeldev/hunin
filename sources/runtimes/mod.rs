use super::{Output::*, PREPARED, Provider};
use anyhow::{Result, bail};
use serde_json::Value;
use std::{path::Path, process::Command};
pub(super) fn providers() -> impl Iterator<Item = Provider> {
    [
        ("go.cpu",File("cpu.pprof","pprof"),"Go process CPU samples","Build cpu.go into the target and call ArmCPU before work. Exclusive runtime/pprof profiler, HUNIN_PPROF and file release gate.",true),
        ("python.wall",Stream("wall.jsonl"),"wall stack snapshots by Python thread","runpy wrapper for CPython or PyPy script with a sampling thread. Can miss GIL-held intervals.",true),
        ("python.calls",Stream("calls.jsonl"),"named Python calls on main thread","runpy wrapper and sys.setprofile. Select function by code name in plan.function.",true),
        ("ruby.calls",Stream("ruby.jsonl"),"CRuby calls by thread and fiber","TracePoint wrapper around load. Select method with plan.function.",true),
        ("php.calls",Stream("php.jsonl"),"Zend function call count","Requires Xdebug develop mode with function monitor. Select function with plan.function.",true),
        ("node.cpu",File("node.cpuprofile","cpuprofile"),"V8 isolate CPU samples","Node --cpu-prof, --cpu-prof-dir and --cpu-prof-name. Exclusive CPU profiler.",false),
        ("hotspot.jfr",File("java.jfr","jfr"),"HotSpot runtime events","-XX:StartFlightRecording with profile settings and dumponexit. Native file only.",false),
        ("coreclr.eventpipe",File("clr.nettrace","nettrace"),"CoreCLR runtime events","DOTNET_EnableEventPipe and EventPipe output path. Native file only.",false),
    ].into_iter().map(|(id,output,scope,setup,hold)|Provider{id,output,scope,setup,hold,modes:PREPARED})
}
pub(super) fn prepare(
    id: &str,
    cmd: &mut Command,
    dir: &Path,
    args: &mut Vec<String>,
    plan: &Value,
) -> Result<()> {
    let helper = match id {
        "go.cpu" => {
            cmd.env("HUNIN_PPROF", dir.join("cpu.pprof"));
            None
        }
        "python.wall" | "python.calls" => Some(("python.py", include_str!("python.py"))),
        "ruby.calls" => Some(("ruby.rb", include_str!("ruby.rb"))),
        "php.calls" => Some(("php.php", include_str!("php.php"))),
        "node.cpu" => {
            args.splice(
                0..0,
                [
                    "--cpu-prof".into(),
                    format!("--cpu-prof-dir={}", dir.display()),
                    "--cpu-prof-name=node.cpuprofile".into(),
                ],
            );
            None
        }
        "hotspot.jfr" => {
            args.insert(
                0,
                format!(
                    "-XX:StartFlightRecording=filename={},settings=profile,dumponexit=true",
                    dir.join("java.jfr").display()
                ),
            );
            None
        }
        "coreclr.eventpipe" => {
            cmd.env("DOTNET_EnableEventPipe", "1")
                .env("DOTNET_EventPipeOutputPath", dir.join("clr.nettrace"));
            None
        }
        _ => bail!("unregistered runtime provider"),
    };
    if let Some((name, code)) = helper {
        std::fs::write(dir.join(name), code)?;
        args.insert(0, dir.join(name).display().to_string());
        cmd.env(
            "HUNIN_FUNCTION",
            plan["function"].as_str().unwrap_or_default(),
        )
        .env(
            "HUNIN_INTERVAL_MS",
            plan["interval_ms"].as_u64().unwrap_or(50).to_string(),
        );
        if let Stream(file) = super::provider(id).unwrap().output {
            cmd.env("HUNIN_STREAM", dir.join(file));
        }
    }
    Ok(())
}
