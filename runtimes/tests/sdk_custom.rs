//! end-to-end recorder conformance. run with the named loaders and build tools on PATH.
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
import {readFileSync} from "node:fs"
export function run(h) {
  const mode = readFileSync(new URL("./case", import.meta.url), "utf8")
  if (mode.includes(",")) {
    for (const n of mode.split(",")) h.record("many", {i:"é".repeat(+n/2)+"a".repeat(+n%2)})
    h.complete("many")
    return true
  }
  const x = ["original"]
  h.record("many", {i:0})
  h.record("one", {x})
  x[0] = "mutated"
  if (mode==="missing") return h.complete("empty")
  if (mode==="duplicate") return !h.record("one", {x})
  if (mode==="late") return h.complete("many") && !h.record("many", {i:1})
  if (mode==="invalid") return !h.record("many", {i:NaN})
  for (let i=1;i<(mode==="full"?255:256);i++) if(h.record("many", {i}) !== (i<255)) return false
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
import os
def run(h):
    mode = os.environ["SDK_CASE"]
    if "," in mode:
        for n in map(int, mode.split(",")):
            h.record("many", {"i": "é"*(n//2) + "a"*(n%2)})
        h.complete("many")
        return True
    x = ["original"]
    h.record("many", {"i": 0})
    h.record("one", {"x": x})
    x[0] = "mutated"
    if mode == "missing": return h.complete("empty")
    if mode == "duplicate": return not h.record("one", {"x":x})
    if mode == "late": return h.complete("many") and not h.record("many", {"i":1})
    if mode == "invalid": return not h.record("many", {"i":float("nan")})
    if mode == "full": end = h.span("loop")
    for i in range(1, 255 if mode == "full" else 256):
        assert h.record("many", {"i": i}) == (i < 255)
    if mode == "full":
        end()
        h.mark("done")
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
    $mode = getenv("SDK_CASE");
    if (str_contains($mode, ",")) {
        foreach (explode(",", $mode) as $n) $h->record("many", ["i"=>str_repeat("é",intdiv((int)$n,2)).str_repeat("a",$n%2)]);
        $h->complete("many");
        return true;
    }
    $x = ["original"];
    $h->record("many", ["i"=>0]);
    $h->record("one", ["x"=>&$x]);
    $x[0] = "mutated";
    if ($mode==="missing") return $h->complete("empty");
    if ($mode==="duplicate") return !$h->record("one", ["x"=>$x]);
    if ($mode==="late") return $h->complete("many") && !$h->record("many", ["i"=>1]);
    if ($mode==="invalid") return !$h->record("many", ["i"=>NAN]);
    for ($i=1; $i<($mode==="full"?255:256); $i++) if ($h->record("many", ["i"=>$i]) !== ($i<255)) return false;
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
  mode = ENV.fetch("SDK_CASE")
  if mode.include?(",")
    mode.split(",").map(&:to_i).each { |n| h.record("many", {"i"=>"é"*(n/2)+"a"*(n%2)}) }
    h.complete("many")
    return true
  end
  x = ["original"]
  h.record("many", {"i"=>0})
  h.record("one", {"x"=>x})
  x[0] = "mutated"
  return h.complete("empty") if mode=="missing"
  return !h.record("one", {"x"=>x}) if mode=="duplicate"
  return h.complete("many") && !h.record("many", {"i"=>1}) if mode=="late"
  return !h.record("many", {"i"=>Float::NAN}) if mode=="invalid"
  (1..(mode=="full" ? 254 : 255)).each { |i| raise unless h.record("many", {"i"=>i}) == (i < 255) }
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
import ("strings";"os";"strconv";"math")
func run(h *Hunin) any {
    mode:=os.Getenv("SDK_CASE")
    if strings.Contains(mode,",") {
        for _,s:=range strings.Split(mode,",") {
            n,_:=strconv.Atoi(s)
            h.Record("many",map[string]any{"i":strings.Repeat("é",n/2)+strings.Repeat("a",n%2)})
        }
        h.Complete("many")
        return true
    }
    x:=[]any{"original"}
    h.Record("many",map[string]any{"i":uint64(0)})
    h.Record("one",map[string]any{"x":x})
    x[0]="mutated"
    limit:=256
    switch mode {
    case "missing":return h.Complete("empty")
    case "duplicate":return !h.Record("one",map[string]any{"x":x})
    case "late":return h.Complete("many") && !h.Record("many",map[string]any{"i":1})
    case "invalid":return !h.Record("many",map[string]any{"i":math.NaN()})
    case "full":limit=255
    }
    for i:=1;i<limit;i++ { if h.Record("many",map[string]any{"i":i})!=(i<255){return false} }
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
        let mode=std::env::var("SDK_CASE").unwrap();
        if mode.contains(',') {
            for n in mode.split(','){
                let n=n.parse::<usize>().unwrap();
                let text="é".repeat(n/2)+&"a".repeat(n%2);
                h.record("many",hunin::object([("i",text.into())]));
            }
            h.complete("many");
            return true;
        }
        let mut x=String::from("original");
        h.record("many",hunin::object([("i",0_u64.into())]));
        h.record("one",hunin::object([("x",hunin::array([x.as_str().into()]))]));
        x.clear();
        let limit=match mode.as_str() {
            "missing"=>return h.complete("empty"),
            "duplicate"=>return !h.record("one",hunin::object([("x",hunin::array([x.into()]))])),
            "late"=>return h.complete("many") && !h.record("many",hunin::object([("i",1_u64.into())])),
            "invalid"=>return !h.record("many",hunin::object([("i",f64::NAN.into())])),
            "full"=>255_u64,
            _=>256,
        };
        for i in 1..limit {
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
    const char *mode=getenv("SDK_CASE");
    if(strchr(mode,',')){
        char data[65530];
        while(*mode){
            char *end;
            long n=strtol(mode,&end,10);
            if(n<1 || n>=65530)return 0;
            for(long i=0;i+1<n;i+=2){data[i]=(char)0xc3;data[i+1]=(char)0xa9;}
            if(n%2)data[n-1]='a';
            data[n]=0;
            hunin_field row[]={{"i",hunin_string(data)}};
            hunin_record(h,"many",hunin_object(row,1));
            mode=*end?end+1:end;
        }
        hunin_complete(h,"many");
        return 1;
    }
    char x[]="original";
    hunin_value a[]={hunin_string(x)};
    hunin_field one[]={{"x",hunin_array(a,1)}};
    for(int i=0;i<(strcmp(mode,"full")?256:255);i++){
        hunin_field row[]={{"i",hunin_unsigned(i)}};
        if(hunin_record(h,"many",hunin_object(row,1))!=(i<255))return 0;
        if(!i){
            hunin_record(h,"one",hunin_object(one,1));x[0]='!';
            if(!strcmp(mode,"missing"))return hunin_complete(h,"empty");
            if(!strcmp(mode,"duplicate"))return !hunin_record(h,"one",hunin_object(one,1));
            if(!strcmp(mode,"late"))return hunin_complete(h,"many") && !hunin_record(h,"many",hunin_object(row,1));
            if(!strcmp(mode,"invalid")){
                row[0].value=hunin_float(NAN);
                return !hunin_record(h,"many",hunin_object(row,1));
            }
        }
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
            var mode=System.getenv("SDK_CASE");
            if (mode.contains(",")){
                for(String part:mode.split(",")){
                    int n=Integer.parseInt(part);
                    h.record("many",Map.of("i","\u00e9".repeat(n/2)+"a".repeat(n%2)));
                }
                h.complete("many");
                return true;
            }
            var x=new ArrayList<>(List.of("original"));
            h.record("many",Map.of("i",0L));
            h.record("one",Map.of("x",x));
            x.clear();
            if(mode.equals("missing"))return h.complete("empty");
            if(mode.equals("duplicate"))return !h.record("one",Map.of("x",x));
            if(mode.equals("late"))return h.complete("many") && !h.record("many",Map.of("i",1));
            if(mode.equals("invalid"))return !h.record("many",Map.of("i",Double.NaN));
            for(int i=1;i<(mode.equals("full")?255:256);i++) if(h.record("many",Map.of("i",i))!=(i<255))return false;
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
    var mode=System.Environment.GetEnvironmentVariable("SDK_CASE");
    if (mode.Contains(",")){
        foreach(string part in mode.Split(',')){
            int n=int.Parse(part);
            h.Record("many",new Dictionary<string,object>{{"i",new string('é',n/2)+new string('a',n%2)}});
        }
        h.Complete("many");
        return true;
    }
    var x = new List<string>{"original"};
    h.Record("many",new Dictionary<string,object>{{"i",0UL}});
    h.Record("one",new Dictionary<string,object>{{"x",x}});
    x.Clear();
    if(mode=="missing")return h.Complete("empty");
    if(mode=="duplicate")return !h.Record("one",new Dictionary<string,object>{{"x",x}});
    if(mode=="late")return h.Complete("many") && !h.Record("many",new Dictionary<string,object>{{"i",1}});
    if(mode=="invalid")return !h.Record("many",new Dictionary<string,object>{{"i",double.NaN}});
    for(int i=1;i<(mode=="full"?255:256);i++) if(h.Record("many",new Dictionary<string,object>{{"i",i}})!=(i<255))return false;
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
    let root = tempfile::tempdir().unwrap();
    sdk::scaffold("javascript", &root.path().join("sdk")).unwrap();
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
        .current_dir(root.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}
