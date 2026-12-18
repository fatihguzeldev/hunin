use super::*;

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
