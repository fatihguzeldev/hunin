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
    // The Java status keys are written after a full 64 KiB singleton.
    let original = if runtime == Runtime::Java {
        "a".repeat(65526)
    } else {
        "original".to_owned()
    };
    assert_eq!(delivery.records[1].payload, json!({"x":[original]}));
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

#[test]
#[ignore = "requires go"]
fn go() {
    check(
        "go",
        "",
        Runtime::Executable,
        "probe.go",
        r#"package main
func run(h *Hunin) any {
    x:=[]any{"original"}
    h.Record("many",map[string]any{"i":uint64(0)})
    h.Record("one",map[string]any{"x":x})
    x[0]="mutated"
    for i:=1;i<256;i++ { if h.Record("many",map[string]any{"i":i})!=(i<255){return false} }
    return h.Complete("many") && h.Complete("empty")
}"#,
        &["go", "build", "-o", PROBE, "probe.go", "hunin.go"],
        PROBE,
    );
}

#[test]
#[ignore = "requires rustc"]
fn rust() {
    check(
        "rust",
        "",
        Runtime::Executable,
        "probe.rs",
        r#"mod hunin;
fn main() -> std::io::Result<()> {
    hunin::run(|h|{
        let mut x=String::from("original");
        h.record("many",hunin::object([("i",0_u64.into())]));
        h.record("one",hunin::object([("x",hunin::array([x.as_str().into()]))]));
        x.clear();
        for i in 1..256_u64 {
            if h.record("many",hunin::object([("i",i.into())]))!=(i<255){return false}
        }
        h.complete("many") && h.complete("empty")
    })
}"#,
        &["rustc", "--edition=2024", "probe.rs"],
        PROBE,
    );
}

#[test]
#[ignore = "requires cc and c++"]
fn c_and_cpp() {
    for (language, compiler, file) in [("c", "cc", "probe.c"), ("cpp", "c++", "probe.cpp")] {
        check(
            language,
            "",
            Runtime::Executable,
            file,
            r#"
#define _POSIX_C_SOURCE 200809L
#include "hunin.h"
int run(hunin *h){
    char x[]="original";
    hunin_value a[]={hunin_string(x)};
    hunin_field one[]={{"x",hunin_array(a,1)}};
    for(int i=0;i<256;i++){
        hunin_field row[]={{"i",hunin_unsigned(i)}};
        if(hunin_record(h,"many",hunin_object(row,1))!=(i<255))return 0;
        if(!i){hunin_record(h,"one",hunin_object(one,1));x[0]='!';}
    }
    return hunin_complete(h,"many") && hunin_complete(h,"empty");
}
int main(void){return hunin_run(run);}
"#,
            &[compiler, "-Wall", "-Werror", file, "-o", PROBE],
            PROBE,
        );
    }
}

#[test]
#[ignore = "requires javac and java"]
fn java() {
    check(
        "java",
        "java",
        Runtime::Java,
        "Probe.java",
        r#"
import java.util.*;
public class Probe {
    public static void main(String[] args) throws Exception {
        Hunin.run(h -> {
            var x=new ArrayList<>(List.of("a".repeat(65526)));
            h.record("many",Map.of("i",0L));
            h.record("one",Map.of("x",x));
            x.clear();
            for(int i=1;i<256;i++) if(h.record("many",Map.of("i",i))!=(i<255))return false;
            return h.complete("many") && h.complete("empty");
        });
    }
}"#,
        &["javac", "Probe.java", "Hunin.java"],
        "Probe.class",
    );
}

#[test]
#[ignore = "requires dotnet 10"]
fn csharp() {
    check(
        "csharp",
        "dotnet",
        Runtime::Dotnet,
        "Probe.cs",
        r#"
using System.Collections.Generic;
Hunin.Run(h => {
    var x = new List<string>{"original"};
    h.Record("many",new Dictionary<string,object>{{"i",0UL}});
    h.Record("one",new Dictionary<string,object>{{"x",x}});
    x.Clear();
    for(int i=1;i<256;i++) if(h.Record("many",new Dictionary<string,object>{{"i",i}})!=(i<255))return false;
    return h.Complete("many") && h.Complete("empty");
});"#,
        &[
            "dotnet",
            "build",
            "Probe.csproj",
            "-o",
            "result",
            "--disable-build-servers",
            "-p:NuGetAudit=false",
        ],
        "result/Probe.dll",
    );
}

#[test]
#[ignore = "requires node"]
fn javascript_invalid_and_late_calls_are_never_silent() {
    let script = r#"
import assert from "node:assert/strict";
import {createRecorder} from "./sdk/hunin.mjs";
const cycle={};cycle.self=cycle;
let invoked=false;
for(const v of [undefined,NaN,Infinity,2**53,1n,new Array(1),"\udc00",cycle,
                {get a(){invoked=true}}, {toJSON(){invoked=true}}, "a".repeat(65529)]){
  const r=createRecorder(undefined,"+s");
  assert.equal(r.hunin.record("s",{v:1}),true);
  assert.equal(r.hunin.record("s",{v}),false);
  assert.equal(r.hunin.complete("s"),false);
  assert.equal(r.finish(true).custom,null);
}
assert.equal(invoked,false);
for(const invalid of [h=>h.complete("one"),h=>h.record("other",{}),
                       h=>h.record("one",{}),h=>h.complete("s"),h=>h.record("s",{})]){
  const r=createRecorder(undefined,"1one\n+s");
  assert(r.hunin.record("one",{v:"a".repeat(65528)}));
  assert(r.hunin.complete("s"));
  assert.equal(invalid(r.hunin),false);
  assert.equal(r.finish(true).custom,null);
}
const r=createRecorder(undefined,"+s");
for(let i=0;i<14;i++)assert(r.hunin.record("s",{v:"a".repeat(65528)}));
assert.equal(r.hunin.record("s",{v:"a".repeat(65528)}),false);
assert(r.hunin.record("s",{v:"still fits"}));
assert(r.hunin.complete("s"));
const sealed=r.finish(true);
assert.equal(r.hunin.record("s",{v:1}),false);
assert.equal(r.hunin.complete("s"),false);
assert.deepEqual(sealed.custom.status.s,{retained:15,dropped:1,complete:true});
assert.equal(createRecorder().finish(true).custom,undefined);
"#;
    let output = Command::new(executable("node"))
        .args(["--input-type=module", "-e", script])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}
