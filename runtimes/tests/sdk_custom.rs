//! End-to-end recorder conformance. Run with the named loaders and build tools on PATH.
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

fn executable(name: &str) -> PathBuf {
    let key = format!("HUNIN_{}", name.to_uppercase());
    std::env::var_os(&key)
        .map(PathBuf::from)
        .or_else(|| {
            std::env::split_paths(&std::env::var_os("PATH")?)
                .map(|p| p.join(name))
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
    if !build.is_empty() {
        let output = Command::new(build[0])
            .args(&build[1..])
            .current_dir(&work)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let entry = work.join(entry);
    let exe = if runtime == Runtime::Executable {
        entry.clone()
    } else {
        executable(loader)
    };
    run(&exe, &entry, runtime);
}

fn run(exe: &Path, entry: &Path, runtime: Runtime) {
    let area = tempfile::tempdir().unwrap();
    let mut probe = sdk::prepare(runtime, exe, entry, area.path()).unwrap();
    let schemas=CustomSchemas::parse(&json!({"one":{"x":["string"]},"many":{"$many":{"i":"unsigned"}},"empty":{"$many":{"i":"unsigned"}}})).unwrap();
    sdk::configure_custom(&mut probe.launch, &schemas);
    let mut process = PreparedProcess::spawn(&probe.launch).unwrap();
    let timeout = Duration::from_secs(20);
    process.await_ready(timeout).unwrap();
    process.release().unwrap();
    assert!(process.wait_for_work(timeout).unwrap());
    process.finish().unwrap();
    let result = process.wait(timeout).unwrap();
    assert!(result.success, "{result:?}");
    let extraction = probe.extract("target", Limits::default()).unwrap();
    assert_eq!(extraction.records[0].payload["output"], true);
    let delivery = extraction.custom.unwrap().unwrap();
    delivery.validate(&schemas).unwrap();
    assert_eq!(
        delivery.status(),
        json!({"one":{"retained":1,"dropped":0,"complete":true},"many":{"retained":255,"dropped":1,"complete":true},"empty":{"retained":0,"dropped":0,"complete":true}})
    );
    assert!(!delivery.complete());
    assert_eq!(delivery.records[0].payload, json!({"i":0}));
    assert_eq!(delivery.records[1].payload, json!({"x":["original"]}));
    assert_eq!(delivery.records[255].payload, json!({"i":254}));
}

#[test]
#[ignore = "requires node with type stripping, bun and deno"]
fn javascript_and_typescript() {
    for (loader, runtime) in [
        ("node", Runtime::Node),
        ("bun", Runtime::Bun),
        ("deno", Runtime::Deno),
    ] {
        for (language, file) in [("javascript", "probe.mjs"), ("typescript", "probe.mts")] {
            check(
                language,
                loader,
                runtime,
                file,
                r#"
export function run(h) {
  const x = ["original"]
  h.record("many", {i:0})
  h.record("one", {x})
  x[0] = "mutated"
  for (let i=1;i<256;i++) if(h.record("many", {i}) !== (i<255)) return false
  return h.complete("many") && h.complete("empty")
}"#,
                &[],
                file,
            );
        }
    }
}

#[test]
#[ignore = "requires python3 and pypy"]
fn python_and_pypy() {
    for (loader, runtime) in [("python3", Runtime::Python), ("pypy", Runtime::Pypy)] {
        check(
            "python",
            loader,
            runtime,
            "probe.py",
            r#"
def run(h):
    x = ["original"]
    h.record("many", {"i": 0})
    h.record("one", {"x": x})
    x[0] = "mutated"
    for i in range(1, 256):
        assert h.record("many", {"i": i}) == (i < 255)
    return h.complete("many") and h.complete("empty")
"#,
            &[],
            "probe.py",
        );
    }
}

#[test]
#[ignore = "requires php and ruby"]
fn php_and_ruby() {
    check(
        "php",
        "php",
        Runtime::Php,
        "probe.php",
        r#"<?php
function run(Hunin $h) {
    $x = ["original"];
    $h->record("many", ["i"=>0]);
    $h->record("one", ["x"=>&$x]);
    $x[0] = "mutated";
    for ($i=1; $i<256; $i++) if ($h->record("many", ["i"=>$i]) !== ($i<255)) return false;
    return $h->complete("many") && $h->complete("empty");
}"#,
        &[],
        "probe.php",
    );
    check(
        "ruby",
        "ruby",
        Runtime::Ruby,
        "probe.rb",
        r#"
def run(h)
  x = ["original"]
  h.record("many", {"i"=>0})
  h.record("one", {"x"=>x})
  x[0] = "mutated"
  (1..255).each { |i| raise unless h.record("many", {"i"=>i}) == (i < 255) }
  h.complete("many") && h.complete("empty")
end
"#,
        &[],
        "probe.rb",
    );
}
