//! end-to-end recorder conformance. run with the named loaders and build tools on PATH.
mod compiled;
mod exact;
mod project;
mod scripts;
use hunin_core::{execution::PreparedProcess, records::CustomSchemas};
use hunin_runtimes::{
    Limits,
    sdk::{self, Runtime},
};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const PROBE: &str = if cfg!(windows) { "probe.exe" } else { "probe" };

fn executable(name: &str) -> PathBuf {
    let key = format!("HUNIN_{}", name.to_uppercase());
    std::env::var_os(&key)
        .or_else(|| {
            if name == "python3" {
                std::env::var_os("HUNIN_PYTHON")
            } else {
                None
            }
        })
        .map(PathBuf::from)
        .or_else(|| {
            std::env::split_paths(&std::env::var_os("PATH")?)
                .map(|p| p.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
                .find(|p| p.is_file())
        })
        .unwrap_or_else(|| panic!("set {key}"))
}

fn check(
    language: &str,
    loader: &str,
    runtime: Runtime,
    file: &str,
    source: &str,
    build: &[&str],
    entry: &str,
) {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    sdk::scaffold(language, &work).unwrap();
    fs::write(work.join(file), source).unwrap();
    if let Some((compiler, args)) = build.split_first() {
        let compiler = executable(compiler);
        let output = Command::new(&compiler)
            .args(args)
            .current_dir(&work)
            .output()
            .unwrap_or_else(|error| {
                panic!("failed to build {language} with {compiler:?}: {error}")
            });
        assert!(output.status.success(), "{output:?}");
    }
    let entry = work.join(entry);
    let exe = if runtime == Runtime::Executable {
        entry.clone()
    } else {
        executable(loader)
    };
    let normal = CustomSchemas::parse(&json!({
        "one":{"x":["string"]},"many":{"$many":{"i":"unsigned"}},"empty":{"$many":{"i":"unsigned"}}
    }))
    .unwrap();
    let bytes = CustomSchemas::parse(&json!({"many":{"$many":{"i":"string"}}})).unwrap();
    for case in [
        "missing",
        "duplicate",
        "late",
        "invalid",
        "full",
        "overflow",
    ] {
        let result = run(&exe, &entry, runtime, &normal, case);
        if matches!(case, "duplicate" | "late" | "invalid") {
            assert!(result.is_err(), "{language} {loader} {case}");
            continue;
        }
        let delivery = result.unwrap();
        delivery.validate(&normal).unwrap();
        let retained = if case == "missing" { 1 } else { 255 };
        assert_eq!(
            delivery.status(),
            json!({
                "one":{"retained":1,"dropped":0,"complete":true},
                "many":{"retained":retained,"dropped":usize::from(case == "overflow"),"complete":case != "missing"},
                "empty":{"retained":0,"dropped":0,"complete":true}
            }),
            "{language} {loader} {case}"
        );
        assert_eq!(delivery.complete(), case == "full");
        assert_eq!(delivery.records[0].payload, json!({"i":0}));
        assert_eq!(delivery.records[1].payload, json!({"x":["original"]}));
        for i in 1..retained {
            assert_eq!(delivery.records[i + 1].payload, json!({"i":i}));
        }
    }

    // a numeric case lists string lengths. each {"i":""} costs 8 bytes,
    // plus 10 for ["many",...] and its separator in the recorder's buffer.
    const WIDTH: usize = 65536 - 8;
    for offset in [-1, 0, 1] {
        for budget in [false, true] {
            let mut lengths = if budget { vec![WIDTH; 14] } else { vec![1] };
            let last = if budget { WIDTH - 15 * 10 } else { WIDTH };
            lengths.push(last.checked_add_signed(offset).unwrap());
            let case = lengths
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let result = run(&exe, &entry, runtime, &bytes, &case);
            if !budget && offset > 0 {
                assert!(result.is_err(), "{language} {loader} oversized row");
                continue;
            }
            let delivery = result.unwrap();
            delivery.validate(&bytes).unwrap();
            if offset > 0 {
                lengths.pop();
            }
            assert_eq!(
                delivery.status(),
                json!({"many":{
                    "retained":lengths.len(), "dropped":usize::from(offset > 0), "complete":true
                }}),
                "{language} {loader} {case}"
            );
            for (row, n) in delivery.records.iter().zip(lengths) {
                let text = row.payload["i"].as_str().unwrap();
                assert_eq!(text.len(), n);
                assert!(text == "é".repeat(n / 2) + &"a".repeat(n % 2));
            }
        }
    }
}

fn run(
    exe: &Path,
    entry: &Path,
    runtime: Runtime,
    schemas: &CustomSchemas,
    case: &str,
) -> hunin_runtimes::Result<sdk::Delivery> {
    let area = tempfile::tempdir().unwrap();
    let mut probe = sdk::prepare(runtime, exe, entry, area.path()).unwrap();
    sdk::configure_custom(&mut probe.launch, schemas);
    // deno's scoped grants allow the fixture directory but no extra env keys.
    if matches!(runtime, Runtime::Node | Runtime::Bun | Runtime::Deno) {
        fs::write(entry.with_file_name("case"), case).unwrap();
    } else {
        probe
            .launch
            .environment
            .insert("SDK_CASE".into(), case.into());
    }
    if matches!(runtime, Runtime::Python | Runtime::Pypy) {
        probe.launch.environment.extend([
            ("LC_ALL".into(), "C".into()),
            ("PYTHONCOERCECLOCALE".into(), "0".into()),
            ("PYTHONUTF8".into(), "0".into()),
        ]);
    }
    let mut process = PreparedProcess::spawn(&probe.launch).unwrap();
    let timeout = Duration::from_secs(20);
    process.await_ready(timeout).unwrap();
    process.release().unwrap();
    assert!(
        process
            .wait_for_work(timeout)
            .unwrap_or_else(|err| panic!("{exe:?} {case} {err}"))
    );
    process.finish().unwrap();
    let result = process.wait(timeout).unwrap();
    assert!(result.success, "{result:?}");
    let extraction = probe.extract("target", Limits::default()).unwrap();
    let report = &extraction.records.last().unwrap().payload;
    assert_eq!(report["output"], true);
    if matches!(runtime, Runtime::Python | Runtime::Pypy) && case == "full" {
        // GetTickCount64 can read the same tick across the entire batch on windows pypy.
        let span = extraction.records[0].payload["value"].as_u64().unwrap();
        let mark = extraction.records[1].payload["value"].as_u64().unwrap();
        assert!(span > 0 && span <= mark && mark <= report["duration_ns"].as_u64().unwrap());
    }
    extraction.custom.unwrap()
}
