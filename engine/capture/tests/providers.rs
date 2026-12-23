use base64::{Engine, engine::general_purpose::STANDARD};
use hunin_capture::{preview, record, sdk};
use serde_json::{Value, json};
use std::{fs, process::Command};

fn invoke(plan: Value) -> (Value, Vec<Value>) {
    let mut rows = vec![];
    let result = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |_, mut row| {
            if let Some(artifact) = row.get("artifact") {
                let data = STANDARD
                    .decode(artifact["base64"].as_str().unwrap())
                    .unwrap();
                if artifact["raw_only"] == true {
                    row = json!({"native_bytes":data.len()});
                } else {
                    row = serde_json::from_slice(&data).unwrap();
                }
            }
            rows.push(row);
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    (result, rows)
}
#[test]
#[ignore = "requires JDK, dotnet and prebuilt TraceExport"]
fn managed_profiles() {
    for (language, source, tool, converter) in [
        (
            "java",
            "hotspot.jfr",
            "jfr_tool",
            std::path::Path::new(&std::env::var("JAVA_HOME").unwrap()).join("bin/jfr"),
        ),
        (
            "csharp",
            "coreclr.eventpipe",
            "eventpipe_tool",
            std::path::PathBuf::from(std::env::var("HUNIN_TRACE_EXPORT").unwrap()),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let bundle = sdk(language).unwrap();
        for (name, text) in bundle["files"].as_object().unwrap() {
            fs::write(dir.path().join(name), text.as_str().unwrap()).unwrap();
        }
        let mut args = bundle["build"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap());
        let mut cmd = Command::new(args.next().unwrap());
        cmd.args(args).current_dir(dir.path());
        if language == "csharp" {
            cmd.args(["--disable-build-servers", "-p:UseSharedCompilation=false"]);
        }
        assert!(cmd.status().unwrap().success());
        let mut plan = bundle["plan"].clone();
        plan["sources"] = json!(["sdk", source]);
        plan[tool] = json!(converter);
        plan["cwd"] = json!(dir.path());
        let (result, rows) = invoke(plan);
        assert_eq!(result["status"], "complete", "{result}");
        assert!(
            rows.iter()
                .any(|r| r["native_bytes"].as_u64().is_some_and(|n| n > 100))
        );
        if language == "java" {
            assert!(rows.last().unwrap()["recording"]["events"].is_array())
        } else {
            assert!(
                rows.last().unwrap()["events"]
                    .as_array()
                    .is_some_and(|v| !v.is_empty())
            )
        }
    }
}
#[test]
#[ignore = "requires Bun"]
fn bun_cpu() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.ts"),"function work(n:number):number{return Math.sqrt(n)}; let x=0; for(let i=0;i<1e7;i++) x+=work(i); console.log(x)").unwrap();
    let (result, rows) = invoke(
        json!({"mode":"prepared","argv":["bun","a.ts"],"sources":["bun.cpu"],"cwd":dir.path()}),
    );
    assert_eq!(result["status"], "complete", "{result}");
    assert!(rows[0]["nodes"].is_array());
}
#[test]
#[ignore = "requires Xdebug"]
fn xdebug_calls() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("work.php"),
        "<?php function recursive($n){if ($n>0) recursive($n-1);} recursive(7);",
    )
    .unwrap();
    for (name, calls) in [("recursive", 8), ("absent", 0)] {
        let (result, rows) = invoke(
            json!({"mode":"prepared","argv":["php","work.php"],"function":name,"xdebug":std::env::var("HUNIN_XDEBUG").unwrap(),"sources":["php.calls"],"cwd":dir.path()}),
        );
        assert_eq!(result["status"], "complete", "{result}");
        assert_eq!(rows[0]["value"], calls);
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires Metal on Apple Silicon and swiftc"]
fn metal_commands() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = sdk("metal").unwrap();
    for (name, text) in bundle["files"].as_object().unwrap() {
        fs::write(dir.path().join(name), text.as_str().unwrap()).unwrap();
    }
    let mut args = bundle["build"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap());
    assert!(
        Command::new(args.next().unwrap())
            .args(args)
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let mut plan = bundle["plan"].clone();
    plan["cwd"] = json!(dir.path());
    let (out, rows) = invoke(plan.clone());
    assert_eq!(out["status"], "complete", "{out}");
    let gpu: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "gpu_execution")
        .collect();
    assert_eq!(gpu.len(), 4);
    assert_ne!(gpu[0]["operation"], gpu[1]["operation"]);
    assert!(
        gpu.iter()
            .all(|r| r["raw_uint64_samples"].as_array().unwrap().len() >= 2
                && r["gpu_end_s"].as_f64() > r["gpu_start_s"].as_f64())
    );
    assert_eq!(gpu[2]["counter_scope"], "render_encoder");
    assert_eq!(gpu[2]["raw_uint64_samples"].as_array().unwrap().len(), 4);
    assert_eq!(gpu[3]["requested_bytes"], 16384);
    let mut mixed = plan.clone();
    mixed["argv"] = json!(["./probe", "mixed"]);
    mixed["gpu"] = json!({"passes":[["timestamp"],["timestamp"]],"max_passes":2});
    assert!(preview(&mixed).is_err());
    mixed["gpu"]["allow_replay"] = json!(true);
    let effects = preview(&mixed).unwrap()["effects"].clone();
    assert_eq!(effects["passes"], 2);
    assert_eq!(effects["launches"], 1);
    let (out, replayed) = invoke(mixed.clone());
    assert_eq!(out["status"], "complete", "{out}");
    for pass in 0..2 {
        let commands: Vec<_> = replayed
            .iter()
            .filter(|r| r["pass"] == pass && r["name"] == "gpu_execution")
            .collect();
        assert_eq!(commands.len(), 4);
        assert_ne!(commands[0]["queue_id"], commands[1]["queue_id"]);
        assert_eq!(commands[0]["pipeline_id"], commands[1]["pipeline_id"]);
        assert_eq!(commands[0]["replay"], pass == 1);
        assert_eq!(
            commands[2]["additional_encoder"]["counter_scope"],
            "compute_encoder"
        );
        assert_eq!(
            commands[2]["additional_encoder"]["raw_uint64_samples"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let checks = replayed
            .iter()
            .find(|r| r["pass"] == pass && r["name"] == "gpu_pass_end")
            .unwrap();
        assert_eq!(checks["checks"]["checked_pixels"], 4096);
        assert_eq!(checks["checks"]["checked_elements"], 196608);
    }
    assert!(
        replayed
            .iter()
            .any(|r| r["native_bytes"].as_u64().is_some_and(|n| n > 1024))
    );
    mixed["gpu"]["passes"][1] = json!(["missing-set"]);
    let (rejected, rows) = invoke(mixed);
    assert_eq!(rejected["execution"]["released"], false);
    assert!(!rows.iter().any(|r| r["name"] == "gpu_execution"));
    plan["metal_set"] = json!("missing-set");
    let (bad, rows) = invoke(plan);
    assert_eq!(bad["execution"]["released"], false);
    assert!(!rows.iter().any(|row| row["name"] == "gpu_execution"));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires access to macOS sample"]
fn macos_wall_stacks() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("work.c"),
        r#"
#include <time.h>
#include <stdio.h>
__attribute__((noinline)) void hot(void) {
    clock_t start=clock();
    while(clock()-start < 2*CLOCKS_PER_SEC) {}
}
int main(void){hot();puts("done");return 0;}"#,
    )
    .unwrap();
    assert!(
        Command::new("cc")
            .args(["-g", "work.c", "-o", "probe"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let plan = json!({"mode":"launch","argv":["./probe"],"cwd":dir.path(),"sources":["process","macos.sample"],"checks":{"stdout":"done\n"}});
    let mut report = String::new();
    let out = record(
        &plan,
        &preview(&plan).unwrap(),
        &mut |_, row| {
            if let Some(data) = row["artifact"]["base64"].as_str() {
                report = String::from_utf8(STANDARD.decode(data).unwrap()).unwrap();
            }
            Ok(())
        },
        &mut || Ok(None),
    )
    .unwrap();
    assert!(
        report.contains("Call graph:") && report.contains("hot  (in probe)"),
        "{out} {}",
        report.chars().take(1700).collect::<String>()
    );
}

#[test]
#[ignore = "requires CPython and Node.js"]
fn allocations_and_gc() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("work.py"),"import gc\nitems = [bytearray(2000) for _ in range(5000)]\ngc.collect()\nprint(len(items))").unwrap();
    fs::write(dir.path().join("work.cjs"),"global.items = Array.from({length:5000},(_,i)=>({i,data:Array(100).fill(i)}));global.gc();console.log(global.items.length);setTimeout(()=>{},120);").unwrap();
    for (argv, sources, metric) in [
        (
            json!(["python3", "work.py"]),
            json!(["python.memory"]),
            "traced_peak",
        ),
        (
            json!(["node", "--expose-gc", "work.cjs"]),
            json!(["node.memory", "node.cpu"]),
            "used_heap_size",
        ),
    ] {
        let plan = json!({"mode":"prepared","argv":argv,"sources":sources,"cwd":dir.path(),"checks":{"stdout":"5000\n"}});
        let (result, rows) = invoke(plan);
        assert_eq!(result["status"], "complete", "{result}");
        assert!(
            rows.iter()
                .any(|r| r["name"] == metric && r["value"].as_u64().is_some_and(|n| n > 100_000))
        );
        assert!(rows.iter().any(|r| r["name"] == "gc_duration"));
        assert!(
            rows.iter()
                .any(|r| r["kind"] == "sample" && r["stack"].is_array() && r["unit"] == "bytes")
        );
    }
}

#[test]
#[ignore = "requires Deno"]
fn deno_cpu() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("work.ts"),"function measured(n:number):number{return Math.sin(n)}; let x=0;for(let i=0;i<1e7;i++) x+=measured(i);console.log(x)").unwrap();
    let mut plan = json!({"mode":"prepared","argv":["deno","run","--allow-write","--allow-sys=inspector","work.ts"],"sources":["deno.cpu"],"cwd":dir.path()});
    let (result, rows) = invoke(plan.clone());
    assert_eq!(result["status"], "complete", "{result}");
    assert!(rows[0]["samples"].as_array().is_some_and(|s| !s.is_empty()));
    plan["argv"] = json!(["deno", "run", "work.ts"]);
    assert_eq!(preview(&plan).unwrap()["admissible"], false);
}
