use hunin_runtimes::{Limits, browser::safari};
use std::{fs, path::PathBuf, process::Command, time::Duration};
#[test]
#[ignore = "requires HUNIN_BABEL_NODE and HUNIN_BABEL_ROOT"]
fn generic_function_instrumentation_preserves_checked_completion_and_declares_loss() {
    let node = PathBuf::from(std::env::var("HUNIN_BABEL_NODE").unwrap());
    let babel = PathBuf::from(std::env::var("HUNIN_BABEL_ROOT").unwrap());
    let area = tempfile::tempdir().unwrap();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/browser/safari-semantics.js");
    let instrumented = area.path().join("observed.js");
    let binding = area.path().join("observed.json");
    safari::instrument(
        &node,
        &babel,
        &fixture,
        &instrumented,
        &binding,
        area.path(),
    )
    .unwrap();
    // the second declared script reuses only the exact owned compiler implementation.
    safari::instrument(
        &node,
        &babel,
        &fixture,
        &area.path().join("second.js"),
        &area.path().join("second.json"),
        area.path(),
    )
    .unwrap();
    let runner = area.path().join("probe.cjs");
    fs::write(&runner,r#"const fs=require('node:fs'),vm=require('node:vm'),{performance}=require('node:perf_hooks');
(async()=>{const [original,instrumented,binding,output]=process.argv.slice(2);const meta=JSON.parse(fs.readFileSync(binding));const source=fs.readFileSync(original,'utf8'),observed=fs.readFileSync(instrumented,'utf8');const baseline=vm.createContext({performance});vm.runInContext(source,baseline);const expected=await baseline.run();const context=vm.createContext({performance});vm.runInContext(observed,context);context.unrelated();context.__HuninObservation.start({bindings:[meta],max_events:10000});const result=await context.run();const profile=context.__HuninObservation.stop();context.unrelated();
const observer=context.__HuninObservation;
observer.start({bindings:[meta],max_events:4});
for(let i=0;i<64;i++){
  context.unrelated();
  const block=observer.drain(i);
  if(block.sequence!==i+1||block.events.length!==2) throw Error('lost bounded events');
}
let rejected=false;
try{observer.drain(63)}catch{rejected=true;}
if(!rejected||observer.stop(64).lost_events!==0)throw Error('drain acknowledgement failed');
const isolated=vm.createContext({performance});
vm.runInContext(observed,isolated);
isolated.__HuninObservation.start({bindings:[meta]});
isolated.__HuninObservation.launch(null);
await new Promise(resolve=>setImmediate(resolve));
const block=isolated.__HuninObservation.drain(0);
if(JSON.stringify(block.completion?.value)!==JSON.stringify(expected))throw Error('unexpected response from instrumented page');
isolated.unrelated();
const stopped=isolated.__HuninObservation.stop(1);
if(stopped.events.length||stopped.end_ms!==block.completion.endMs||!(stopped.start_ms<=block.completion.startMs&&block.completion.startMs<=stopped.end_ms))throw Error('observer crossed settlement boundary');
const limitedContext=vm.createContext({performance});vm.runInContext(observed,limitedContext);limitedContext.__HuninObservation.start({bindings:[meta],max_events:4});const limitedResult=await limitedContext.run();const limited=limitedContext.__HuninObservation.stop();if(JSON.stringify(expected)!==JSON.stringify(result)||JSON.stringify(expected)!==JSON.stringify(limitedResult))throw Error('changed application completion');fs.writeFileSync(output,JSON.stringify({expected,result,profile,limited}));})().catch(error=>{console.error(error);process.exitCode=1});"#).unwrap();
    let output = area.path().join("result.json");
    let mut command = Command::new(&node);
    command.args([runner.as_path(), &fixture, &instrumented, &binding, &output]);
    hunin_platforms::tools::require_success(
        hunin_platforms::tools::run(
            &mut command,
            area.path(),
            Duration::from_secs(20),
            64 * 1024,
        )
        .unwrap(),
    )
    .unwrap();
    let result: serde_json::Value = serde_json::from_slice(&fs::read(output).unwrap()).unwrap();
    assert_eq!(
        result["result"],
        serde_json::json!({"method":24,"total":15,"recur":4,"caught":true,"override":17,"strict":true,"lexical":true,"delayed":7,"first":3,"returned":23,"generatorFinally":1,"rejection":true})
    );
    let profile = safari::extract(
        &serde_json::to_vec(&result["profile"]).unwrap(),
        "page",
        Limits::default(),
    )
    .unwrap();
    assert!(profile.capture_complete);
    assert!(profile.records.iter().any(|r| r.schema == "safari.call"
        && r.function.as_deref() == Some("fail")
        && r.payload["kind"] == "exit"
        && r.payload["body_throw"] == true));
    assert!(
        !profile
            .records
            .iter()
            .any(|r| r.schema == "safari.call" && r.function.as_deref() == Some("unrelated"))
    );
    assert!(profile.records.iter().any(|r| r.schema == "safari.call"
        && r.function.as_deref() == Some("returnsRejected")
        && r.payload["kind"] == "exit"
        && r.payload["body_throw"] == false));
    let limited = safari::extract(
        &serde_json::to_vec(&result["limited"]).unwrap(),
        "page",
        Limits::default(),
    )
    .unwrap();
    assert!(!limited.capture_complete);
    assert!(result["limited"]["lost_events"].as_u64().unwrap() > 0);
    for (name, text) in [
        ("eval.js", "function unsafe(){return eval('1+1')}"),
        ("with.js", "with({x:1}){x}"),
        ("shadow.js", "const globalThis={};function f(){return 1}"),
        ("hoisted.js", "function Map(){};globalThis.run=()=>1"),
        (
            "hoisted-boolean.js",
            "function Boolean(){};globalThis.run=()=>1",
        ),
    ] {
        let file = area.path().join(name);
        fs::write(&file, text).unwrap();
        assert!(
            safari::instrument(
                &node,
                &babel,
                &file,
                &area.path().join(format!("{name}.out.js")),
                &area.path().join(format!("{name}.json")),
                area.path()
            )
            .is_err()
        );
    }
}

#[test]
#[ignore = "requires HUNIN_BABEL_NODE and HUNIN_BABEL_ROOT"]
fn suspended_bodies_cannot_close_or_mark_loss_in_a_later_capture() {
    let node = PathBuf::from(std::env::var("HUNIN_BABEL_NODE").unwrap());
    let babel = PathBuf::from(std::env::var("HUNIN_BABEL_ROOT").unwrap());
    let area = tempfile::tempdir().unwrap();
    let source = area.path().join("suspension.js");
    fs::write(&source, "function first(){};async function waitA(){await new Promise(resolve=>globalThis.resumeA=resolve);return 1};async function waitB(){await new Promise(resolve=>globalThis.resumeB=resolve);return 2}").unwrap();
    let script = area.path().join("instrumented.js");
    let binding = area.path().join("binding.json");
    safari::instrument(&node, &babel, &source, &script, &binding, area.path()).unwrap();
    let runner = area.path().join("run.cjs");
    fs::write(&runner,r#"const vm=require('node:vm'),fs=require('node:fs'),{performance}=require('node:perf_hooks');
(async()=>{const [script,binding,out]=process.argv.slice(2),source=fs.readFileSync(script,'utf8'),meta=JSON.parse(fs.readFileSync(binding));const results=[];for(const maximum of [10000,1]){const page=vm.createContext({performance});vm.runInContext(source,page);page.__HuninObservation.start({bindings:[meta],max_events:maximum});page.first();const a=page.waitA();const old=page.__HuninObservation.stop();const ack=page.__HuninObservation.start({bindings:[meta]});if(!ack.active||ack.script_count!==1)throw Error('missing start acknowledgement');const b=page.waitB();page.resumeA();if(await a!==1)throw Error('changed first result');page.resumeB();if(await b!==2)throw Error('changed second result');results.push({old,current:page.__HuninObservation.stop()});}fs.writeFileSync(out,JSON.stringify(results));})().catch(e=>{console.error(e);process.exitCode=1});"#).unwrap();
    let output = area.path().join("profiles.json");
    let mut command = Command::new(&node);
    command.args([runner.as_path(), &script, &binding, &output]);
    hunin_platforms::tools::require_success(
        hunin_platforms::tools::run(
            &mut command,
            area.path(),
            Duration::from_secs(20),
            64 * 1024,
        )
        .unwrap(),
    )
    .unwrap();
    let profiles: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(output).unwrap()).unwrap();
    for value in profiles {
        let current = safari::extract(
            &serde_json::to_vec(&value["current"]).unwrap(),
            "page",
            Limits::default(),
        )
        .unwrap();
        assert!(current.capture_complete);
        assert!(current.records.iter().any(|r| r.schema == "safari.call"
            && r.function.as_deref() == Some("waitB")
            && r.payload["kind"] == "exit"));
        assert!(
            !current
                .records
                .iter()
                .any(|r| r.schema == "safari.call" && r.function.as_deref() == Some("waitA"))
        );
        assert_eq!(value["current"]["lost_events"], 0);
    }
}

#[test]
#[ignore = "requires HUNIN_BABEL_NODE and HUNIN_BABEL_ROOT"]
fn strict_tail_calls_are_rejected_before_publishing_instrumented_source() {
    let node = PathBuf::from(std::env::var("HUNIN_BABEL_NODE").unwrap());
    let babel = PathBuf::from(std::env::var("HUNIN_BABEL_ROOT").unwrap());
    let area = tempfile::tempdir().unwrap();
    for (index, source) in [
        "'use strict';function loop(n){return loop(n-1)}",
        "function ownStrict(){'use strict';return next()}",
        "'use strict';function f(x){return x?next():0}",
        "'use strict';function f(x){return x||next()}",
        "'use strict';function f(){return (side(),next())}",
        "'use strict';const f=()=>next?.()",
        "class Example{method(){return next()}}",
        "'use strict';function f(){try{return next()}finally{side()}}",
    ]
    .iter()
    .enumerate()
    {
        let path = area.path().join(format!("tail-{index}.js"));
        std::fs::write(&path, source).unwrap();
        let output = area.path().join(format!("tail-{index}.out.js"));
        let binding = area.path().join(format!("tail-{index}.json"));
        let error =
            safari::instrument(&node, &babel, &path, &output, &binding, area.path()).unwrap_err();
        assert!(error.to_string().contains("tail-call"), "{error}");
        assert!(!output.exists());
        assert!(!binding.exists());
    }
    for (index, source) in [
        "'use strict';function recurse(n){return n?recurse(n-1)+1:0}",
        "function sloppy(){return next()}",
        "'use strict';async function f(){return next()}",
        "'use strict';function* f(){return next()}",
        "'use strict';function f(){return (side(),0)}",
    ]
    .iter()
    .enumerate()
    {
        let path = area.path().join(format!("safe-{index}.js"));
        std::fs::write(&path, source).unwrap();
        safari::instrument(
            &node,
            &babel,
            &path,
            &area.path().join(format!("safe-{index}.out.js")),
            &area.path().join(format!("safe-{index}.json")),
            area.path(),
        )
        .unwrap();
    }
}

#[test]
#[ignore = "requires HUNIN_BABEL_NODE and HUNIN_BABEL_ROOT"]
fn program_lexical_intrinsic_names_do_not_enter_the_observer_scope() {
    let node = PathBuf::from(std::env::var("HUNIN_BABEL_NODE").unwrap());
    let babel = PathBuf::from(std::env::var("HUNIN_BABEL_ROOT").unwrap());
    let area = tempfile::tempdir().unwrap();
    let source = area.path().join("shadowed.js");
    fs::write(&source,"'use strict';const Map=5,Object=7,Function=11,Array=13,Number=17,Error=19,Boolean=23;globalThis.run=()=>Map+Object+Function+Array+Number+Error+Boolean;").unwrap();
    let output = area.path().join("observed.js");
    let binding = area.path().join("binding.json");
    safari::instrument(&node, &babel, &source, &output, &binding, area.path()).unwrap();
    let runner = area.path().join("runner.cjs");
    fs::write(&runner,r#"const vm=require('node:vm'),fs=require('node:fs'),{performance}=require('node:perf_hooks');const [original,observed,binding,out]=process.argv.slice(2);const before=vm.createContext({performance}),after=vm.createContext({performance});vm.runInContext(fs.readFileSync(original,'utf8'),before);vm.runInContext(fs.readFileSync(observed,'utf8'),after);after.__HuninObservation.start({bindings:[JSON.parse(fs.readFileSync(binding))]});const expected=before.run(),actual=after.run();if(expected!==95||actual!==expected)throw Error('changed lexical bindings');fs.writeFileSync(out,JSON.stringify(after.__HuninObservation.stop()));"#).unwrap();
    let profile = area.path().join("profile.json");
    let mut command = Command::new(&node);
    command.args([&runner, &source, &output, &binding, &profile]);
    hunin_platforms::tools::require_success(
        hunin_platforms::tools::run(
            &mut command,
            area.path(),
            Duration::from_secs(20),
            64 * 1024,
        )
        .unwrap(),
    )
    .unwrap();
    let extracted =
        safari::extract(&fs::read(profile).unwrap(), "page", Limits::default()).unwrap();
    assert!(extracted.capture_complete);
    assert_eq!(
        extracted
            .records
            .iter()
            .filter(|r| r.schema == "safari.call")
            .count(),
        2
    );
}
