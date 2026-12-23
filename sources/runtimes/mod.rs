pub(super) mod export;
pub(crate) mod javascript;
pub(crate) mod node_heap;
use super::{Output::*, PREPARED, Provider};
use anyhow::{Result, bail};
use serde_json::Value;
use std::{path::Path, process::Command};
pub(super) fn providers() -> impl Iterator<Item = Provider> {
    [
        ("go.cpu",File("cpu.pprof","pprof"),"Go process CPU samples","Build cpu.go into the target and call ArmCPU before work. Exclusive runtime/pprof profiler, HUNIN_PPROF and file release gate.",true),
        ("python.cprofile",File("aggregate.prof","cprofile"),"function totals and caller aggregates","cProfile runpy wrapper. Python or PyPy script. Exit only, worker coverage depends on interpreter. No worker identities or occurrence timing. Verifies the profiler before release.",true),
        ("python.memory",Stream("python-memory.jsonl"),"interpreter live allocations and GC callback intervals","CPython runpy + tracemalloc depth 16, up to 4096 sites, gc.callbacks. Rolling sessions also read live and peak bytes after each collection. Includes helper activity and omits untraced allocators.",true),
        ("node.memory",Stream("node-memory.jsonl"),"main V8 isolate live heap samples and GC entries","--require preload, inspector HeapProfiler at 32768 bytes, perf_hooks and heap statistics. Allocations surviving at the exit callback include helper activity.",true),
        ("node.tasks",Stream("tasks.jsonl"),"runtime async resource events and observed worker creation","--require async_hooks preload in main and inheriting workers. Up to 8192 reports per isolate. Hooks and synchronous writes affect scheduling. Worker creation does not identify messages.",false),
        ("deno.tasks",Stream("tasks.jsonl"),"main isolate async resource events exposed by Deno","deno run --preload with async_hooks. Requires --allow-write. Up to 8192 reports. Promise and worker visibility depend on runtime support. Synchronous writes affect scheduling.",false),
        ("pypy.jit",Stream("pypy-jit.jsonl"),"PyPy JIT compilations, bridges and tracing abort notifications","Requires a PyPy script and exclusive pypyjit hooks. Replaces hooks in the launched interpreter. 8192 notifications or 15 MiB. Missing callbacks, execution and code retirement are unknown.",true),
        ("python.wall",Stream("wall.jsonl"),"wall stack snapshots by Python thread","runpy wrapper for CPython or PyPy script with a sampling thread. Can miss GIL-held intervals.",true),
        ("python.calls",Stream("calls.jsonl"),"named Python and native calls with timed caller edges on main and threading workers","runpy wrapper and sys.setprofile. Worker coverage requires threading.getprofile. 8192 timed events plus totals. Select function by code name in plan.function.",true),
        ("ruby.wall",Stream("ruby-wall.jsonl"),"wall stack snapshots of visible CRuby threads","Load a script with a sampling thread using Thread.list and backtrace_locations in this Ractor. GVL-held work may be missed. 512 frames per sample.",true),
        ("ruby.calls",Stream("ruby.jsonl"),"CRuby calls, returns, exceptions, thread lifetimes and fiber switches","TracePoint wrapper around load. Up to 8192 timed events plus totals. Select method with plan.function.",true),
        ("php.calls",Stream("php.jsonl"),"Zend function call count","Requires Xdebug develop mode with function monitor. Select function with plan.function.",true),
        ("node.cpu",File("0.cpuprofile","cpuprofile"),"V8 main and inherited worker isolate CPU samples","Node --require with node:inspector. Exclusive CPU profiler. Exports on isolate exit. Debugger records script identities, reads matching inputs, checks strip-mode TypeScript and retains declared source maps. 128 isolates, 64 MiB total.",false),
        ("deno.cpu",File("0.cpuprofile","cpuprofile"),"Deno V8 samples on main isolate and explicitly instrumented workers","deno run --preload with node:inspector and beforeunload export. Requires explicit --allow-write --allow-sys=inspector. Debugger records script identities and retained matching scripts and maps. Worker SDK callback requires --allow-env=HUNIN_JS_PROFILE. Explicit exit bypasses export. 128 isolates, 64 MiB total.",false),
        ("bun.cpu",File("bun.cpuprofile","cpuprofile"),"JavaScriptCore main VM and explicitly instrumented worker CPU samples","Bun --cpu-prof, --cpu-prof-dir and --cpu-prof-name. Exclusive profiler. Worker SDK uses HUNIN_JS_PROFILE and bun:jsc sampling which can continue to worker exit. Script builds unavailable. 128 isolates, 64 MiB total.",false),
        ("hotspot.jfr",File("java.jfr","jfr"),"HotSpot runtime events","-XX:StartFlightRecording with profile settings and dumponexit. Raw recording only unless jfr_tool is set. jfr_events enables named events and selects the JSON export, with zero thresholds for supported waits, I/O, loading and compilation.",false),
        ("coreclr.eventpipe",File("clr.nettrace","nettrace"),"CoreCLR runtime events","DOTNET_EnableEventPipe and EventPipe output path. Raw recording only unless eventpipe_tool is set. eventpipe_providers replaces the default provider set. TraceExport reads declared portable PDB inputs for managed source lines.",false),
    ].into_iter().map(|(id,output,scope,setup,hold)|Provider{id,output,scope,setup,hold,modes:PREPARED})
}
pub(super) fn prepare(
    id: &str,
    cmd: &mut Command,
    dir: &Path,
    args: &mut Vec<String>,
    plan: &Value,
    binding: &Value,
) -> Result<()> {
    if matches!(id, "deno.cpu" | "bun.cpu") {
        std::fs::write(dir.join("isolates.jsonl"), [])?;
        cmd.env("HUNIN_JS_PROFILE", dir);
    }
    if id.starts_with("python.") || id == "pypy.jit" {
        std::fs::write(dir.join("_hunin_gate.py"), include_str!("python_gate.py"))?;
    }
    let helper = match id {
        "go.cpu" => {
            cmd.env("HUNIN_PPROF", dir.join("cpu.pprof"));
            None
        }
        "python.cprofile" => Some(("profile_main.py", include_str!("profile_main.py"))),
        "python.memory" => Some(("python_memory.py", include_str!("python_memory.py"))),
        "node.memory" => Some(("node_memory.cjs", include_str!("node_memory.cjs"))),
        "pypy.jit" => {
            std::fs::write(dir.join("_hunin_jit.py"), include_str!("pypy_jit.py"))?;
            cmd.env("HUNIN_PYPY_JIT", "1");
            Some(("python.py", include_str!("python.py")))
        }
        "python.wall" | "python.calls" => Some(("python.py", include_str!("python.py"))),
        "ruby.calls" | "ruby.wall" => Some(("ruby.rb", include_str!("ruby.rb"))),
        "php.calls" => Some(("php.php", include_str!("php.php"))),
        "node.tasks" | "deno.tasks" => {
            javascript::tasks(id, dir, args)?;
            None
        }
        "node.cpu" | "deno.cpu" => {
            javascript::prepare(
                id,
                dir,
                args,
                binding,
                plan["inputs"].as_array().map_or(0, Vec::len),
            )?;
            None
        }
        "bun.cpu" => {
            if let Some(spec) = binding.get("bun_scripts") {
                javascript::bun::prepare(spec, dir, args)?;
            }
            args.splice(
                0..0,
                [
                    "--cpu-prof".into(),
                    format!("--cpu-prof-dir={}", dir.display()),
                    "--cpu-prof-name=bun.cpuprofile".into(),
                ],
            );
            None
        }
        "hotspot.jfr" => {
            let (_, settings) = export::jfr_settings(plan)?;
            args.insert(0, "-Xlog:jfr+startup=off".into());
            args.insert(
                0,
                format!(
                    "-XX:StartFlightRecording=filename={},settings=profile,dumponexit=true{settings}",
                    dir.join("java.jfr").display()
                ),
            );
            None
        }
        "coreclr.eventpipe" => {
            cmd.env("DOTNET_EnableEventPipe", "1")
                .env("DOTNET_EventPipeConfig", export::eventpipe_config(plan)?)
                .env("DOTNET_EventPipeOutputPath", dir.join("clr.nettrace"));
            None
        }
        _ => bail!("unregistered runtime provider"),
    };
    if let Some((name, code)) = helper {
        std::fs::write(dir.join(name), code)?;
        if id == "python.memory" {
            cmd.env(
                "HUNIN_MEMORY_AT_GC",
                if plan.get("rolling").is_some() {
                    "1"
                } else {
                    "0"
                },
            );
        }
        if id == "node.memory" {
            if let Some(fields) = plan.get("node_heap_fields") {
                cmd.env("HUNIN_NODE_HEAP_FIELDS", fields.to_string());
            }
            args.insert(0, format!("--require={}", dir.join(name).display()));
        } else {
            args.insert(0, dir.join(name).display().to_string());
        }
        if id == "php.calls"
            && let Some(path) = plan["xdebug"].as_str()
        {
            args.splice(
                0..0,
                [
                    "-d".into(),
                    format!("zend_extension={path}"),
                    "-d".into(),
                    "xdebug.mode=develop".into(),
                ],
            );
        }
        cmd.env(
            "HUNIN_FUNCTION",
            if id.ends_with(".calls") {
                plan["function"].as_str().unwrap_or_default()
            } else {
                ""
            },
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
