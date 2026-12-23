"""Exercise real runtime isolates and task links in isolated local projects."""

import hashlib
import json
import shutil
import subprocess
import unittest

from workspace import Client

PROGRAM = """import {Worker, isMainThread, workerData} from 'node:worker_threads';
import {handoff, runTask, observe} from './hunin.mjs';
import {compress} from './library.mjs';

function measured() {
  const deadline=performance.now()+90;
  while (performance.now()<deadline) {}
}
import {profileWorker} from './worker-profile.mjs';
if (isMainThread) {
 await runTask('origin', async () => {
  await new Promise(resolve => setTimeout(resolve, 20));
  observe('event', 'after_await');
  const token = handoff();
  const worker = new Worker(new URL(import.meta.url), {type:'module', workerData:{token}});
  measured();
  await new Promise((resolve,reject)=>worker.once('exit',resolve).once('error',reject));
  if (compress() > 0) console.log(1777);
 });
} else {
 await profileWorker(() => runTask('linked', async () => {
  await new Promise(resolve => setTimeout(resolve, 5));
  observe('event', 'worker_after_await');
  observe('start','local',null,'','same');measured();observe('end','local',null,'','same')
 }, workerData.token));
 runTask('unlinked', () => observe('event','no_transfer'));
 globalThis.close?.();
}
"""


class JavaScript(Client):
    def setUp(self):
        super().setUp()
        sdk = self.run_op("sdk", language="bun")
        (self.root / "hunin.mjs").write_text(sdk["files"]["hunin.mjs"])
        (self.root / "worker-profile.mjs").write_text(sdk["files"]["worker-profile.mjs"])
        (self.root / "library.mjs").write_text("""
import {gzipSync} from 'node:zlib';
export function compress() {
  let length = 0;
  for (let i=0;i<3;i++) length += gzipSync(new Uint8Array(8*1024*1024)).length;
  return length;
}
""")

    def capture(self, runtime, name, path, inputs, *, tasks=False, partial=False, bun_scripts=None):
        args = [runtime]
        if runtime == "deno":
            args.extend(["run", "--allow-write", "--allow-sys=inspector"])
            if tasks:
                args.extend(["--allow-env=HUNIN_SDK,HUNIN_JS_PROFILE", "--allow-read=."])
        elif runtime == "node" and path.endswith("mts"):
            args.append("--experimental-strip-types")
        args.append(path)
        sources = [runtime + ".cpu"]
        if tasks:
            sources.append("sdk")
            if runtime != "bun":
                sources.append(runtime + ".tasks")
        plan = dict(
            argv=args,
            cwd=str(self.root),
            sources=sources,
            mode="prepared",
            inputs=inputs,
            checks={"exit_code": 0, "stdout": "1777\n"},
        )
        if bun_scripts:
            plan["bun_scripts"] = bun_scripts
        direct = subprocess.check_output(args, cwd=self.root, text=True, timeout=15)
        self.assertEqual(direct, "1777\n")
        handle = self.run_op("record", request=name, plan=plan)["id"]
        item = self.run_op("wait", id=handle, timeout_ms=20000, expected_exit=0)
        self.assertEqual(item["status"], "partial" if partial else "complete", item["summary"])
        self.assertTrue(all(c["passed"] for c in item["summary"]["checks"]))
        return handle, item

    def rows(self, handle, source, limit=100, **query):
        return self.run_op("query", id=handle, source=source, query=query, limit=limit)["rows"]

    def test_worker_messages_and_unlinked_callbacks(self):
        for runtime in ["node", "deno", "bun"]:
            for language in ["mjs", "mts"]:
                with self.subTest(runtime=runtime, language=language):
                    name = runtime + "-" + language
                    path = "worker." + language
                    script = (
                        PROGRAM
                        if language == "mjs"
                        else PROGRAM.replace("measured() {", "measured():void {")
                    )
                    (self.root / path).write_text(script)
                    handle, item = self.capture(
                        runtime, name, path, [path, "hunin.mjs", "worker-profile.mjs"], tasks=True
                    )
                    events = self.rows(handle, "sdk")
                    tasks = {e["label"]: e for e in events if e["name"] == "task_entry"}
                    sent = next(e for e in events if e["name"] == "handoff_sent")
                    after = next(e for e in events if e["name"] == "after_await")
                    self.assertEqual(after["task"], tasks["origin"]["task"])
                    child = next(e for e in events if e["name"] == "worker_after_await")
                    self.assertEqual(child["task"], tasks["linked"]["task"])
                    self.assertEqual(child["worker"], tasks["linked"]["worker"])
                    self.assertNotEqual(sent["worker"], tasks["linked"]["worker"])
                    self.assertEqual(tasks["unlinked"]["links"], [])
                    self.assertEqual(tasks["linked"]["links"][0]["from"], sent["links"][0]["to"])
                    edges = self.rows(
                        handle, "sdk", op="relations", node={"transfer": sent["transfer"]}
                    )
                    self.assertEqual({e["link"]["type"] for e in edges}, {"send", "receive"})
                    native = self.rows(handle, runtime + ".cpu", anywhere="compress")
                    self.assertTrue(
                        any(
                            any(
                                f["name"] == "compress" and f["url"].endswith("/library.mjs")
                                for f in row["stack"]
                            )
                            and any(
                                "zlib" in f["url"] or f["name"] in ("gzipSync", "writeSync")
                                for f in row["stack"]
                            )
                            for row in native
                        )
                    )
                    if runtime != "bun":
                        loaded = next(f for f in native[0]["stack"] if f["name"] == "compress")
                        self.assertIn("execution_context", loaded)
                        self.assertNotIn("original", loaded)
                    if runtime != "bun":
                        timers = self.rows(
                            handle, runtime + ".tasks", where={"resource_type": "Timeout"}
                        )
                        self.assertTrue(any(e["name"] == "async_init" for e in timers))
                        self.assertTrue(
                            self.rows(handle, runtime + ".tasks", where={"name": "async_before"})
                        )
                    for worker in ["0", tasks["linked"]["worker"]]:
                        sample = self.rows(
                            handle,
                            runtime + ".cpu",
                            limit=1,
                            anywhere="measured",
                            where={"worker": worker},
                        )[0]
                        self.assertEqual(sample["pid"], item["summary"]["execution"]["pid"])
                        self.assertEqual(
                            sample["engine"], "javascriptcore" if runtime == "bun" else "v8"
                        )
                        self.assertIn("time_ns", sample)
                        if runtime == "bun" and worker != "0":
                            self.assertEqual(sample["clock"], "javascriptcore.sampling")
                            self.assertTrue(
                                any(
                                    r.get("delta_ns", 0) > 0
                                    for r in self.rows(
                                        handle,
                                        runtime + ".cpu",
                                        where={"worker": worker},
                                        anywhere="measured",
                                    )
                                )
                            )
                        else:
                            self.assertIn("delta_us", sample)
                        if runtime != "bun":
                            location = next(
                                frame for frame in sample["stack"] if frame["name"] == "measured"
                            )
                            self.assertGreater(location["execution_context"], 0)
                            if runtime == "node" or (language == "mjs" and worker == "0"):
                                self.assertEqual(location["original"]["lineNumber"], 4)
                                if language == "mts":
                                    self.assertEqual(
                                        location["original"]["sha256"],
                                        hashlib.sha256(script.encode()).hexdigest(),
                                    )

    def test_vm_replacement_cannot_inherit_a_mapping(self):
        declared = self.root / "same.js"
        declared.write_text("""function inner() {
 const end=performance.now()+80;
 while (performance.now()<end) {}
 return 1777;
}
inner();
""")
        (self.root / "vm.mjs").write_text("""
import vm from 'node:vm';
import {readFileSync} from 'node:fs';
const url = new URL('./same.js',import.meta.url);
const code = readFileSync(url,'utf8');
const a = vm.runInNewContext(code,{performance},{filename:url.href});
const b = vm.runInNewContext(code.replace('1777','1778'),{performance},{filename:url.href});
if (a+1===b) console.log(a);
""")
        handle, _ = self.capture("node", "vm", "vm.mjs", ["vm.mjs", declared.name])
        reports = self.rows(handle, "node.cpu", where={"kind": "cpuprofile.script"})
        scripts = [r for r in reports if r["url"].endswith("/same.js")]
        self.assertEqual(len(scripts), 2)
        self.assertEqual(len({s["execution_context"] for s in scripts}), 2)
        self.assertEqual(len({s["engine_sha256"] for s in scripts}), 2)
        expected = hashlib.sha256(declared.read_bytes()).hexdigest()
        for script in scripts:
            row = self.rows(
                handle,
                "node.cpu",
                anywhere="inner",
                limit=1,
                where={"stack.0.scope": "engine", "execution_context": script["execution_context"]},
            )[0]
            frame = next(f for f in row["stack"] if f["name"] == "inner")
            self.assertEqual(frame["engine_sha256"], script["engine_sha256"])
            self.assertEqual(frame["execution_context"], script["execution_context"])
            self.assertEqual("original" in frame, script["engine_sha256"] == expected)
            self.assertEqual("reason" in script, script["engine_sha256"] != expected)

    def test_created_worker_without_preload_is_not_covered(self):
        path = "opaque.mjs"
        (self.root / path).write_text("""
import {Worker} from 'node:worker_threads';
for (const options of [{execArgv:[]}, {}]) {
  const worker = new Worker('setTimeout(()=>{},15)', {eval:true, ...options});
  await new Promise((resolve,reject)=>worker.once('exit',resolve).once('error',reject));
}
console.log(1777);
""")
        plan = dict(
            mode="prepared",
            argv=["node", path],
            inputs=[path],
            cwd=str(self.root),
            sources=["node.tasks"],
            checks={"exit_code": 0, "stdout": "1777\n"},
        )
        handle = self.run_op("record", request="opaque", plan=plan)["id"]
        item = self.run_op("wait", id=handle, timeout_ms=10000)
        self.assertEqual(item["status"], "partial")
        self.assertTrue(all(c["passed"] for c in item["summary"]["checks"]))
        source = item["summary"]["sources"][0]
        self.assertEqual(source["status"], "partial")
        exits = self.rows(handle, "node.tasks", where={"name": "worker_exit"})
        self.assertEqual(len(exits), 2)
        self.assertEqual(source["workers_without_hooks"], [exits[0]["child"]])
        hooks = self.rows(handle, "node.tasks", where={"name": "async_events", "kind": "start"})
        self.assertEqual({row["worker"] for row in hooks}, {"0", exits[1]["child"]})

    def test_terminated_worker_leaves_main_isolate_readable(self):
        path = "lost.mjs"
        (self.root / path).write_text("""
import {Worker} from 'node:worker_threads';
const child = new Worker("setInterval(()=>{},1000)", {eval:true});
await new Promise(resolve=>child.once('online',resolve));
await child.terminate();
console.log(1777);
""")
        handle, item = self.capture("node", "lost", path, [path], partial=True)
        self.assertIn("worker 1", item["summary"]["sources"][0]["reason"])
        self.assertTrue(
            self.rows(
                handle, "node.cpu", where={"kind": "cpuprofile.sample", "worker": "0"}, limit=1
            )
        )

    def test_worker_profile_loss_preserves_callback_outcome(self):
        script = """import {Worker,isMainThread,threadId,workerData} from 'node:worker_threads';
import {mkdirSync} from 'node:fs';
import {join} from 'node:path';
import process from 'node:process';
import {profileWorker} from './worker-profile.mjs';
import {observe} from './hunin.mjs';
if (isMainThread) {
 for (const fails of [false,true]) {
   const worker=new Worker(new URL(import.meta.url),{type:'module',workerData:fails});
   await new Promise((resolve,reject)=>worker.once('exit',resolve).once('error',reject));
 }
 observe('value','checksum',1777,'count');
 console.log(1777);
} else {
 let outcome;
 try {
   outcome=await profileWorker(()=>{
     const dir=process.env.HUNIN_JS_PROFILE;
     if(dir) mkdirSync(join(dir,threadId+'.cpuprofile'));
     if(workerData) throw Error('application error');
     return 1777;
   });
 } catch(error) {outcome=error.message;}
 if(outcome !== (workerData ? 'application error' : 1777)) throw Error('worker outcome replaced');
 globalThis.close?.();
}
"""
        path = "callback.mjs"
        for runtime, failure in [("deno", "export"), ("bun", "export"), ("deno", "setup")]:
            with self.subTest(runtime=runtime, failure=failure):
                program = script
                if failure == "setup":
                    program = program.replace(
                        "let outcome;",
                        """const {Session} = await import('node:inspector');
 Session.prototype.connect = () => {throw Error('inspector unavailable')};
 let outcome;""",
                    ).replace("if(dir) mkdirSync(join(dir,threadId+'.cpuprofile'));", "")
                (self.root / path).write_text(program)
                handle, item = self.capture(
                    runtime,
                    runtime + failure,
                    path,
                    [path, "worker-profile.mjs", "hunin.mjs"],
                    tasks=True,
                    partial=True,
                )
                source = item["summary"]["sources"][0]
                self.assertEqual(source["id"], runtime + ".cpu")
                self.assertIn("profile unavailable", source["reason"])
                self.assertTrue(self.rows(handle, runtime + ".cpu", limit=1))

    def test_bun_requires_selected_bytes_and_observed_module_identity(self):
        module = self.root / "work.mts"
        module.write_text("""interface Work {
  amount:number
}
export function measured(ms:number):number {
 const end=performance.now()+ms;
 while(performance.now()<end){}
 return 1777;
}
""")
        main = self.root / "main.mjs"
        main.write_text("""const prior = Error.prepareStackTrace;
const {measured} = await import('./work.mts');
if (prior === Error.prepareStackTrace) console.log(measured(100));
""")
        data = module.read_bytes()
        digest = hashlib.sha256(data).hexdigest()
        inputs = [main.name, module.name]
        plan = dict(
            mode="prepared",
            sources=["bun.cpu"],
            argv=["bun", main.name],
            cwd=str(self.root),
            inputs=inputs,
            bun_scripts=[module.name],
        )
        before = self.run_op("status")
        for change in [
            dict(mode="launch"),
            dict(sources=["process"]),
            dict(sources=[{"id": "bun.cpu", "optional": True}]),
            dict(bun_scripts=[]),
            dict(bun_scripts=[module.name, module.name]),
            dict(bun_scripts=["other.js"]),
        ]:
            self.run_op("preview", plan={**plan, **change}, reject=True)
        preview = self.run_op("preview", plan=plan)
        self.assertEqual(preview["effects"]["bun_scripts"]["modules"][0]["sha256"], digest)
        self.assertEqual(self.run_op("status"), before)
        module.write_bytes(data + b"// changed\n")
        self.run_op("record", request="stale", plan=plan, preview=preview, reject=True)
        module.write_bytes(data)
        handle, _ = self.capture("bun", "bind", main.name, inputs, bun_scripts=[module.name])
        self.assertEqual(module.read_bytes(), data)
        reports = self.rows(handle, "bun.cpu", where={"kind": "cpuprofile.script"})
        self.assertEqual(len(reports), 1)
        self.assertEqual(reports[0]["input_sha256"], digest)
        self.assertNotEqual(reports[0]["instrumented_sha256"], digest)
        self.assertNotIn("engine_sha256", reports[0])
        sample = self.rows(handle, "bun.cpu", limit=1, anywhere="measured")[0]
        frame = next(f for f in sample["stack"] if f["name"] == "measured")
        self.assertEqual(frame["scriptId"], reports[0]["scriptId"])
        self.assertEqual(frame["build"], digest)
        self.assertEqual(frame["original"]["lineNumber"], 3)
        self.assertTrue(frame["original"]["file"].endswith(module.name))

    @unittest.skipUnless(shutil.which("tsc"), "requires tsc")
    def test_separate_and_inline_compiler_maps(self):
        source = self.root / "mapped.mts"
        source.write_text("""export function mapped():void {
 const end=performance.now()+120;
 while(performance.now()<end) {}
}
mapped();
console.log(1777);
""")
        for inline in [True, False]:
            subprocess.run(
                [
                    "tsc",
                    "--module",
                    "esnext",
                    "--target",
                    "es2022",
                    "--inlineSources",
                    "--inlineSourceMap" if inline else "--sourceMap",
                    source.name,
                ],
                cwd=self.root,
                check=True,
                timeout=30,
            )
            for runtime in ["node", "deno", "bun"]:
                with self.subTest(runtime=runtime, inline=inline):
                    inputs = ["mapped.mjs"]
                    if not inline:
                        inputs.append("mapped.mjs.map")
                    handle, _ = self.capture(
                        runtime,
                        runtime + str(inline),
                        "mapped.mjs",
                        inputs,
                        bun_scripts=["mapped.mjs"] if runtime == "bun" else None,
                    )
                    sample = self.rows(handle, runtime + ".cpu", limit=1, anywhere="mapped")[0]
                    frame = next(f for f in sample["stack"] if f["name"] == "mapped")
                    self.assertEqual(frame["original"]["file"], source.name)
                    self.assertEqual(frame["original"]["lineNumber"], 0)
                    self.assertTrue(frame["mapping"])

    def test_mismatched_map_file_keeps_generated_frames(self):
        code = """export function measured() {
 const end=performance.now()+120;
 while(performance.now()<end) {}
}
measured();
console.log(1777);
//# sourceMappingURL=actual.mjs.map
"""
        (self.root / "actual.mjs").write_text(code)
        (self.root / "actual.mjs.map").write_text(
            json.dumps(
                dict(version=3, file="other.mjs", sources=["wrong.ts"], names=[], mappings="AAAA")
            )
        )
        for runtime in ["node", "deno", "bun"]:
            with self.subTest(runtime=runtime):
                handle, _ = self.capture(
                    runtime,
                    runtime,
                    "actual.mjs",
                    ["actual.mjs", "actual.mjs.map"],
                    bun_scripts=["actual.mjs"] if runtime == "bun" else None,
                )
                rows = self.rows(handle, runtime + ".cpu", limit=1, anywhere="measured")
                frame = next(f for f in rows[0]["stack"] if f["name"] == "measured")
                self.assertEqual(
                    frame["build"],
                    hashlib.sha256((self.root / "actual.mjs").read_bytes()).hexdigest(),
                )
                self.assertNotIn("mapping", frame)
                self.assertNotIn("original", frame)
                self.assertTrue(
                    self.rows(
                        handle,
                        runtime + ".cpu",
                        where={
                            "kind": "cpuprofile.script",
                            "reason": "map names a different generated file",
                        },
                    )
                )

    def test_deno_matches_transformed_typescript_and_original_bytes(self):
        if subprocess.run(
            ["deno", "transpile", "--help"], capture_output=True, timeout=10
        ).returncode:
            self.skipTest("Deno transpile command unavailable")
        source = self.root / "main.mts"
        source.write_text("""interface Input {
  n:number
}
function measured(ms:number):number {
 const end=performance.now()+ms;
 while(performance.now()<end){}
 return 1777;
}
console.log(measured(100));
""")
        output = self.root / "generated.mjs"
        sidecar = self.root / "generated.mjs.map"
        for case in ["inline", "separate", "replaced"]:
            with self.subTest(case=case):
                if case == "replaced":
                    data = json.loads(sidecar.read_text())
                    data["sourcesContent"][0] += "\n// different TypeScript"
                    sidecar.write_text(json.dumps(data))
                else:
                    subprocess.run(
                        [
                            "deno",
                            "transpile",
                            "--no-config",
                            "--no-check",
                            "--no-lock",
                            "--no-remote",
                            "--no-npm",
                            "--source-map",
                            case,
                            "-o",
                            output.name,
                            source.name,
                        ],
                        cwd=self.root,
                        check=True,
                        timeout=30,
                        capture_output=True,
                    )
                inputs = [source.name, output.name]
                if case != "inline":
                    inputs.append(sidecar.name)
                handle, _ = self.capture("deno", "native-" + case, source.name, inputs)
                sample = self.rows(handle, "deno.cpu", limit=1, anywhere="measured")[0]
                frame = next(f for f in sample["stack"] if f["name"] == "measured")
                self.assertEqual(frame["lineNumber"], 0)
                if case == "replaced":
                    self.assertNotIn("original", frame)
                    self.assertNotIn("mapping", frame)
                    continue
                self.assertEqual(frame["build"], frame["engine_sha256"])
                self.assertTrue(frame["mapping"])
                self.assertEqual(frame["original"]["lineNumber"], 3)
                self.assertTrue(frame["original"]["file"].endswith(source.name))
                report = self.rows(
                    handle,
                    "deno.cpu",
                    where={"kind": "cpuprofile.script", "scriptId": frame["scriptId"]},
                )[0]
                self.assertEqual(
                    report["input_sha256"], hashlib.sha256(source.read_bytes()).hexdigest()
                )
                self.assertEqual(
                    report["transpiled_sha256"], hashlib.sha256(output.read_bytes()).hexdigest()
                )


if __name__ == "__main__":
    unittest.main()
