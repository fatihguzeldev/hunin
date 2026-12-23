"""Check managed profiles against independently reopened native recordings."""

import cProfile
import json
import marshal
import os
from pathlib import Path
import pstats
import subprocess
import sys
import unittest

from workspace import Client


JAVA = """class Probe {
    static volatile long x;
    static volatile byte[] block;
    static long work(long n) { return n * 3 + 777; }
    static int work(int n) { return n * 7 + 5; }
    public static void main(String[] args) throws Exception {
        Thread t = new Thread(() -> {
            for (int i = 0; i < 3000; i++) {
                for(int j = 0; j < 8000; j++) x = work(x) + work(j);
                block = new byte[64 * 1024];
            }
        }, "allocator");
        t.start();
        Thread.sleep(50);
        t.join();
        System.gc();
        var path = java.nio.file.Path.of("known.bin");
        java.nio.file.Files.write(path, new byte[1777]);
        System.out.println(java.nio.file.Files.readAllBytes(path).length);
    }
}
"""

CS = """using System.Runtime.CompilerServices;
class Probe {
    static long x;
    static volatile byte[] block;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static long work(long n) { return n * 3 + 777; }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int work(int n) { return n * 7 + 5; }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Unlinked() { Thread.Sleep(60); }
    static async Task Resume() {
        await Task.Yield();
        await Task.Delay(25).ConfigureAwait(false);
    }
    public static void Main() {
        var ready = new ManualResetEventSlim();
        Task child = null;
        var maker = Task.Factory.StartNew(() => {
            child = new Task(() => {
                var unlinked = new Thread(Unlinked);
                unlinked.Start();
                Thread.Sleep(30);
                for (int i = 0; i < 1500; i++) {
                    for (int j = 0; j < 8000; j++) x = work(x) + work(j);
                    block = new byte[64 * 1024];
                }
                unlinked.Join();
            }, TaskCreationOptions.LongRunning | TaskCreationOptions.AttachedToParent);
            ready.Set();
        }, TaskCreationOptions.LongRunning);
        ready.Wait();
        var submit = Task.Factory.StartNew(() => {
            child.Start();
            child.Wait();
        }, TaskCreationOptions.LongRunning);
        submit.Wait();
        maker.Wait();
        var resume = Resume();
        resume.Wait();
        File.WriteAllText("tasks.log", $"{maker.Id} {submit.Id} {child.Id} {resume.Id}");
        GC.Collect();
        Console.WriteLine(1000 + 777);
    }
}
"""


class Retained(Client):
    """Offline controls run on every host without the original producer or vendor tools."""

    def portable(self, fmt, data):
        location = self.root / (fmt + ".json")
        location.write_bytes(data if isinstance(data, bytes) else json.dumps(data).encode())
        item = self.run_op("import", path=str(location), format=fmt, request="keep")
        self.assertEqual(item["status"], "complete", item)
        location.unlink()
        copy = self.root / "portable.json"
        self.run_op("export", id=item["id"], path=str(copy), request="pack")
        self.project = self.root / "other"
        self.run_op("init")
        restored = self.run_op("restore", path=str(copy), request="restore")
        copy.unlink()
        return restored["id"]

    def test_cprofile_keeps_recursion_without_assigning_a_thread_or_an_order(self):
        def nested(n):
            return nested(n - 1) if n else len("x")

        def workload():
            return nested(3) + nested(1)

        profiler = cProfile.Profile()
        self.assertEqual(profiler.runcall(workload), 2)
        path = self.root / "aggregate.prof"
        profiler.dump_stats(str(path))
        stats = pstats.Stats(str(path)).stats
        raw = path.read_bytes()
        path.unlink()
        rid = self.portable("cprofile", raw)
        rows = self.run_op("query", id=rid, query={"where": {"name": "nested"}})["rows"]
        self.assertEqual(len(rows), 3)
        key = next(key for key in stats if key[2] == "nested")
        primitive, calls, direct, inclusive, edges = stats[key]
        self.assertEqual((primitive, calls), (2, 6))
        for row in rows:
            self.assertNotIn("worker", row)
            self.assertNotIn("time_ns", row)
            self.assertNotIn("stack", row)
            self.assertEqual(row["units"]["self_seconds"], "s")
            actual = (row["value"], row["primitive_calls"], row["self_seconds"], row["inclusive_seconds"])
            if row["kind"] == "cprofile.function":
                self.assertEqual(actual, (calls, primitive, direct, inclusive))
            else:
                caller = row["caller"]
                self.assertEqual(actual, edges[caller["file"], caller["line"], caller["name"]])
                self.assertEqual(row["links"][0]["to"], row["function"])
        for query in ({"where": {"worker": 1}}, {"interval": [0, 1]}, {"op": "total"}):
            self.run_op("query", reject=True, id=rid, query=query)
        where = {"kind": "cprofile.caller", "name": "nested"}
        counts = self.run_op("query", id=rid, query=dict(where=where, op="total"))
        self.assertEqual(counts["rows"][0]["total"], 6)
        for field in ("inclusive_seconds", "primitive_calls"):
            for options in (
                dict(op="total", field=field),
                dict(op="ratio", denominator=field),
                dict(op="weighted_mean", weight_field=field),
            ):
                error = self.run_op("query", reject=True, id=rid, query=dict(where=where, **options))
                self.assertIn("non-additive", error)

    def test_cprofile_rejects_generic_objects_invalid_references_and_truncated_input(self):
        name = ("test.py", 41, "λ")
        valid = marshal.dumps({name: (1, 2**38, 1.25, 1.5, {})})
        path = self.root / "synthetic.prof"
        path.write_bytes(valid)
        args = dict(format="cprofile", path=str(path))
        self.assertEqual(self.run_op("inspect", **args)["result"]["rows"][0]["value"], 2**38)
        for invalid in (
            valid[:-1], valid + b"0", marshal.dumps({name: (2, 1, 0.0, 0.0, {})}),
            marshal.dumps({name: (1, 1, float("inf"), 0.0, {})}),
            b"{r\0\0\0\0", b"{(\xff\xff\xff\x7f", b"{c",
        ):
            path.write_bytes(invalid)
            self.run_op("inspect", reject=True, **args)

    def test_managed_sample_count_keeps_worker_and_clock(self):
        events = [
            dict(
                type="jdk.ExecutionSample",
                values=dict(
                    startTime="2026-11-16T01:02:03.000000017Z",
                    sampledThread=dict(javaThreadId=worker, osThreadId=worker + 100),
                    state="STATE_RUNNABLE",
                    stackTrace=dict(truncated=True, frames=[]),
                ),
            )
            for worker in (2, 3)
        ]
        # The live converter requires a shutdown event. The file alone
        # cannot add that condition to passive imports or opt out of it.
        bindings = dict(required_event="jdk.Shutdown")
        data = dict(recording=dict(events=events), bindings=bindings)
        path = self.root / "passive.json"
        path.write_text(json.dumps(data))
        self.run_op(
            "import", path=str(path), format="jfr-json", request="fake",
            bindings=bindings, reject=True,
        )
        rid = self.portable("jfr-json", data)
        rows = self.run_op("query", id=rid, query=dict(where=dict(kind="jfr.sample")))["rows"]
        self.assertEqual([row["worker"] for row in rows], [2, 3])
        self.assertEqual([row["os_thread"] for row in rows], [102, 103])
        self.assertTrue(all(r["truncated"] and r["unit"] == "count" for r in rows))
        self.assertEqual(rows[1]["time_ns"] % 1_000_000_000, 17)
        self.assertEqual([r["native"] for r in rows], events)

    def test_gpu_replay_stays_separate_after_input_change(self):
        rows = []
        for n in (0, 1):
            common = dict(
                target="one",
                pid=42,
                program_sha256="abc",
                pass_count=2,
                execution=n + 1,
                pass_order=n,
                replay=bool(n),
            )
            common["pass"] = n
            state = dict(input=n, state="restored", grid=[128, 1, 1], block=[32, 1, 1])
            rows.extend(
                [
                    dict(
                        **common,
                        kind="gpu.metric",
                        name="dram__bytes.sum",
                        device=0,
                        context=5,
                        workload_state=state,
                        replay_key="range",
                        value=2048,
                        unit="bytes",
                    ),
                    dict(
                        **common,
                        kind="event",
                        name="gpu_pass_end",
                        complete=True,
                        checks={"all_elements": True},
                    ),
                ]
            )
        rid = self.portable("json", rows)
        answer = self.run_op("query", id=rid, query={"op": "gpu"})
        group = answer["result"]["pass_membership"][0]
        self.assertEqual(group["status"], "withheld")
        self.assertIn("state", group["reason"])
        self.assertEqual(len(answer["rows"]), 4)


class Managed(Client):
    def test_cprofile(self):
        workload = self.root / "tasks.py"
        workload.write_text(
            """import sys, threading
def work(n):
    return work(n - 1) if n else 1777
def helper():
    work(9)
if __name__ == "__main__":
    with open("starts", "a") as log:
        log.write("1")
    t = threading.Thread(target=helper)
    t.start()
    t.join()
    print(work(2))
    sys.exit(int(sys.argv[1]))
"""
        )
        for exit_code in (0, 7):
            plan = dict(
                mode="prepared", cwd=str(self.root), argv=[sys.executable, "tasks.py", str(exit_code)],
                inputs=["tasks.py"], sources=["python.cprofile"],
                checks=dict(exit_code=exit_code, stdout="1777" + os.linesep),
            )
            review = self.run_op("preview", plan=plan)
            self.assertTrue(review["admissible"], review["sources"])
            incompatible = dict(plan, sources=["python.cprofile", "python.calls"], function="work")
            self.assertFalse(self.run_op("preview", plan=incompatible)["admissible"])
            rid = self.run_op("record", request=f"start-{exit_code}", plan=plan, preview=review)["id"]
            report = self.wait(rid)
            self.assertEqual(report["summary"]["execution"]["exit_code"], exit_code)
            self.assertTrue(all(check["passed"] for check in report["summary"]["checks"]))
            rows = self.run_op(
                "query", id=rid, source="python.cprofile",
                query={"where": {"kind": "cprofile.function", "name": "work"}},
            )["rows"]
            self.assertEqual(len(rows), 1)
            self.assertEqual([a["format"] for a in report["originals"]], ["cprofile"])
            path = self.root / f"stats-{exit_code}"
            self.run_op(
                "export", id=rid, artifact=report["originals"][0]["id"],
                request=f"export-{exit_code}", path=str(path),
            )
            stats = pstats.Stats(str(path)).stats
            primitive, calls, *_ = next(v for k, v in stats.items() if k[2] == "work")
            # The interpreter may count calls from the worker as well.
            self.assertIn((calls, primitive), ((3, 1), (13, 2)))
            self.assertEqual((rows[0]["value"], rows[0]["primitive_calls"]), (calls, primitive))
            self.assertNotIn("worker", rows[0])
        self.assertEqual((self.root / "starts").read_text(), "11")

    def record(self, source, argv, tag, statuses=("complete",), **options):
        plan = dict(
            mode="prepared",
            cwd=str(self.root),
            argv=argv,
            sources=[source],
            checks={"exit_code": 0, "stdout": "1777" + os.linesep},
            **options,
        )
        preview = self.run_op("preview", plan=plan)
        self.assertTrue(preview["admissible"], preview["sources"])
        rid = self.run_op("record", request=tag, preview=preview, plan=plan)["id"]
        report = self.wait(rid)
        self.assertIn(report["status"], statuses, str(report["summary"])[:3000])
        self.rid, self.source = rid, source
        return report

    def export(self, report, fmt):
        original = next(r for r in report["originals"] if r["format"] == fmt)
        output = self.root / ("copy." + fmt)
        self.run_op("export", id=self.rid, artifact=original["id"], path=str(output), request=fmt)
        return output

    def query(self, limit=1000, **where):
        return self.run_op(
            "query",
            id=self.rid,
            source=self.source,
            limit=limit,
            query={"op": "rows", "where": where},
        )["rows"]

    def test_jfr(self):
        tools = Path(os.environ["JAVA_HOME"]) / "bin"
        tool = str(tools / ("jfr.exe" if os.name == "nt" else "jfr"))
        (self.root / "Probe.java").write_text(JAVA)
        subprocess.run([tools / "javac", "Probe.java"], cwd=self.root, timeout=30, check=True)
        argv = [str(tools / "java"), "Probe"]
        events = [
            "jdk.ExecutionSample",
            "jdk.NativeMethodSample",
            "jdk.Compilation",
            "jdk.Deoptimization",
            "jdk.ThreadStart",
            "jdk.ThreadSleep",
            "jdk.ObjectAllocationSample",
            "jdk.GCPhasePause",
            "jdk.GarbageCollection",
            "jdk.FileWrite",
            "jdk.FileRead",
        ]
        config = self.run_op(
            "inspect", path=str(tools.parent / "lib/jfr/profile.jfc"),
            format="jfr-configuration", query={"where": {"name": events[0]}},
        )["result"]["rows"]
        self.assertTrue(config[0]["settings"]["period"]["value"])
        report = self.record(
            "hotspot.jfr", argv, "java", inputs=["Probe.class"], jfr_tool=tool, jfr_metadata=True,
            jfr_events=[
                dict(name=events[0], period_ns=10_000_000), *events[1:-1],
                dict(name=events[-1], threshold_ns=0, stackTrace=True),
            ],
        )
        raw = self.export(report, "jfr")
        metadata = self.export(report, "jfr-metadata")
        self.assertEqual(
            metadata.read_bytes(), subprocess.check_output([tool, "metadata", raw], timeout=30)
        )
        definitions = self.query(kind="jfr.definition", is_event=True)
        self.assertGreater(len(definitions), len(events))
        definition = next(r for r in definitions if r["name"] == "jdk.FileRead")
        size = next(f for f in definition["native_fields"] if f["name"] == "bytesRead")
        self.assertEqual(size["native_type"], "long")
        self.assertIn('@DataAmount("BYTES")', size["annotations"])
        self.assertNotIn("time_ns", definition)
        native = json.loads(
            subprocess.check_output(
                [
                    tool,
                    "print",
                    "--json",
                    "--events",
                    ",".join(events),
                    "--stack-depth",
                    "4096",
                    raw,
                ],
                timeout=30,
            )
        )["recording"]["events"]
        (self.root / "Probe.class").unlink()
        for ty in ["jdk.ExecutionSample", "jdk.GCPhasePause", "jdk.ObjectAllocationSample"]:
            rows = self.query(type=ty)
            self.assertTrue(rows, ty)
            self.assertEqual([r["native"] for r in rows], [e for e in native if e["type"] == ty])
        for row in self.query(type="jdk.ExecutionSample"):
            event = row["native"]["values"]
            self.assertEqual(row["worker"], event["sampledThread"]["javaThreadId"])
            self.assertEqual(row["state"], event["state"])
            self.assertEqual(row["unit"], "count")
            self.assertNotIn("cpu_ns", row)
            stack = event.get("stackTrace")
            if stack:
                self.assertEqual(row["truncated"], stack["truncated"])
                self.assertEqual(len(row["stack"]), len(stack["frames"]))
                for frame, raw_frame in zip(row["stack"], reversed(stack["frames"])):
                    method = raw_frame["method"]
                    self.assertEqual(frame["descriptor"], method["descriptor"])
                    package = method["type"].get("package") or {}
                    self.assertEqual(frame["module"], (package.get("module") or {}).get("name"))
                    self.assertNotIn("compile_id", frame)
        jobs = self.query(type="jdk.Compilation", **{"method.name": "Probe.work"})
        self.assertEqual({row["method"]["descriptor"] for row in jobs}, {"(I)I", "(J)J"})
        self.assertTrue(all(r["compile_id"] and r["code_bytes"] for r in jobs))
        self.assertTrue(all("pause_ns" not in r for r in self.query(type="jdk.GarbageCollection")))
        self.assertTrue(self.query(type="jdk.ThreadSleep", wait_ns={"min": 10_000_000}))
        self.assertTrue(self.query(type="jdk.ThreadStart", thread_name="allocator")[0]["links"])
        for ty in ["jdk.FileWrite", "jdk.FileRead"]:
            self.assertTrue(self.query(type=ty, path="known.bin", application_bytes=1777))

    def test_jfr_recorded_includes_custom_events_and_schema(self):
        tools = Path(os.environ["JAVA_HOME"]) / "bin"
        tool = str(tools / ("jfr.exe" if os.name == "nt" else "jfr"))
        (self.root / "Custom.java").write_text("""
import jdk.jfr.*;
public class Custom {
    @Name("example.Batch") @Label("Batch")
    static class Batch extends Event {
        @Label("Accepted") long accepted;
    }
    public static void main(String[] args) {
        Batch event = new Batch();
        event.accepted = 1777;
        event.commit();
        System.out.println(event.accepted);
    }
}
""")
        subprocess.run([tools / "javac", "Custom.java"], cwd=self.root, timeout=30, check=True)
        report = self.record(
            "hotspot.jfr", [str(tools / "java"), "Custom"], "all",
            inputs=["Custom.class", "Custom$Batch.class"],
            jfr_tool=tool, jfr_events="recorded", jfr_metadata=True,
        )
        raw = self.export(report, "jfr")
        native = json.loads(subprocess.check_output(
            [tool, "print", "--json", "--events", "example.Batch", "--stack-depth", "4096", raw],
            timeout=30,
        ))["recording"]["events"]
        rows = self.query(type="example.Batch")
        self.assertEqual([r["native"] for r in rows], native)
        self.assertEqual([r["native"]["values"]["accepted"] for r in rows], [1777])
        definitions = self.query(kind="jfr.definition", name="example.Batch")
        self.assertEqual(len(definitions), 1)
        fields = definitions[0]["native_fields"]
        self.assertIn("accepted", [field["name"] for field in fields])

    def test_virtual_threads(self):
        tools = Path(os.environ["JAVA_HOME"]) / "bin"
        version = subprocess.check_output([tools / "javac", "-version"], text=True)
        if int(version.split()[1].split(".")[0].split("-")[0]) < 21:
            self.skipTest("JDK 21 virtual threads required")
        jfr = tools / ("jfr.exe" if os.name == "nt" else "jfr")
        (self.root / "Virtual.java").write_text("""
class Virtual {
    static volatile long sink = 1;
    static void work() {
        long start = System.nanoTime();
        while (System.nanoTime() - start < 380000000L) sink = sink * 5 + 1;
    }
    public static void main(String[] args) throws Exception {
        Thread task = Thread.ofVirtual().name("known-job").start(() -> {
            try { Thread.sleep(40); }
            catch (InterruptedException e) { throw new AssertionError(e); }
            work();
        });
        task.join();
        work();
        java.nio.file.Files.writeString(java.nio.file.Path.of("id"), Long.toString(task.threadId()));
        System.out.println(1777);
    }
}
""")
        subprocess.run([tools / "javac", "Virtual.java"], cwd=self.root, timeout=30, check=True)
        events = ["jdk.VirtualThreadStart", "jdk.VirtualThreadEnd", "jdk.ThreadSleep"]
        cpu = sys.platform == "linux" and "jdk.CPUTimeSample" in subprocess.check_output(
            [jfr, "metadata", "--events", "jdk.CPUTimeSample"], text=True
        )
        selected = list(events)
        if cpu:
            events.extend(["jdk.CPUTimeSample", "jdk.CPUTimeSamplesLost"])
            selected.append(dict(name="jdk.CPUTimeSample", period_ns=5_000_000))
        report = self.record(
            "hotspot.jfr",
            [str(tools / "java"), "Virtual"],
            "virtual",
            statuses=("complete", "partial"),
            inputs=["Virtual.class"],
            jfr_tool=str(jfr),
            jfr_events=selected,
        )
        worker = int((self.root / "id").read_text())
        raw = self.export(report, "jfr")
        native = json.loads(
            subprocess.check_output(
                [
                    jfr,
                    "print",
                    "--json",
                    "--events",
                    ",".join(events + ["jdk.DataLoss", "jdk.Shutdown"]),
                    "--stack-depth",
                    "4096",
                    raw,
                ],
                timeout=30,
            )
        )["recording"]["events"]
        rows = [r for r in self.query() if "native" in r]
        self.assertEqual([r["native"] for r in rows], native)
        self.assertTrue(any(r["type"] == "jdk.Shutdown" for r in rows))
        losses = [r for r in rows if r["lost"]]
        self.assertEqual(report["status"], "partial" if losses else "complete")
        for row in losses:
            if row["type"] == "jdk.CPUTimeSamplesLost":
                self.assertEqual(row["lost_samples"], row["native"]["values"]["lostSamples"])
        own = [r for r in rows if r.get("worker") == worker]
        for ty in events[:3]:
            [event] = [r for r in own if r["type"] == ty]
            self.assertTrue(event["virtual"])
            self.assertIsNone(event.get("os_thread"))
        if cpu:
            samples = [r for r in own if r["type"] == "jdk.CPUTimeSample"]
            self.assertTrue(
                any(any(f and f["name"] == "Virtual.work" for f in r["stack"]) for r in samples)
            )
            for row in samples:
                self.assertEqual(row["kind"], "jfr.sample")
                self.assertEqual(row["unit"], "count")
                self.assertEqual(row["sampling_period_ns"], 5_000_000)
                self.assertEqual(row["sample_failed"], row["native"]["values"]["failed"])
                self.assertEqual(row["safepoint_biased"], row["native"]["values"]["biased"])

    def test_eventpipe(self):
        tool = Path(os.environ["HUNIN_TRACE_EXPORT"]).resolve()
        (self.root / "Probe.csproj").write_text("""<Project Sdk="Microsoft.NET.Sdk">
<PropertyGroup>
  <OutputType>Exe</OutputType>
  <TargetFramework>net10.0</TargetFramework>
  <ImplicitUsings>enable</ImplicitUsings>
</PropertyGroup>
</Project>""")

        def build(code):
            (self.root / "Program.cs").write_text(code)
            subprocess.run(
                [
                    "dotnet",
                    "build",
                    "--disable-build-servers",
                    "-p:UseSharedCompilation=false",
                    "-c",
                    "Release",
                ],
                cwd=self.root,
                timeout=60,
                check=True,
            )

        build(CS)
        folder = self.root / "bin" / "Release" / "net10.0"
        pdb = folder / "Probe.pdb"
        argv = ["dotnet", str(folder / "Probe.dll")]
        providers = [
            dict(name="Microsoft-DotNETCore-SampleProfiler", keywords="0xF00000000000", level=4),
            dict(name="Microsoft-Windows-DotNETRuntime", keywords="0x100003801D", level=5),
            dict(
                name="System.Threading.Tasks.TplEventSource", keywords="0xFFFFFFFFFFFFFFFF", level=5
            ),
        ]
        report = self.record(
            "coreclr.eventpipe",
            argv,
            "clr",
            inputs=[str(pdb)],
            eventpipe_tool=str(tool),
            eventpipe_providers=providers,
        )
        raw = self.export(report, "nettrace")
        build(CS.replace("n * 3 + 777", "n * 3 + 778"))
        other = self.root / "alternate.json"
        subprocess.run([tool, raw, other, pdb], timeout=30, check=True)
        alternate = json.loads(other.read_bytes())
        self.assertFalse(alternate["source_binding"]["matched_pdb"])
        header = self.query(kind="eventpipe.recording")[0]["native"]
        self.assertTrue(header["source_binding"]["matched_pdb"])
        self.assertIn("System.Threading.Tasks.TplEventSource", header["observed_providers"])
        self.assertEqual(len(header["providers"]), len(providers))
        jobs = self.query(name="Method/LoadVerbose", method_name="work")
        self.assertEqual(len({r["signature"] for r in jobs}), 2)
        source = self.query(kind="eventpipe.sample")
        self.assertEqual(
            [r["time_qpc"] for r in source],
            [e["time_qpc"] for e in alternate["events"] if e["name"] == "Thread/Sample"],
        )
        frames = [frame for row in source for frame in row["stack"]]
        self.assertTrue(
            any(f.get("file", "").endswith("Program.cs") and "generation" in f for f in frames)
        )
        # Follow the second converter's own dictionary. The replacement PDB
        # must not alter native addresses, stack order, or module identity.
        native = {e["id"]: e for e in alternate["events"]}
        stacks = {s["id"]: s for s in alternate["stacks"]}
        addresses = {f["id"]: f for f in alternate["frames"]}
        for row in source:
            event = native[row["event_id"]]
            cursor = event["stack"]
            stack = []
            while cursor is not None:
                entry = stacks[cursor]
                stack.append(addresses[entry["frame"]])
                cursor = entry["caller"]
            self.assertEqual(row["worker"], event["thread"])
            self.assertEqual(row["sample_type"], event["payload"].get("Type"))
            self.assertEqual(row["unit"], "count")
            self.assertNotIn("cpu_ns", row)
            self.assertIsNone(row["truncated"])
            self.assertEqual(len(row["stack"]), len(stack))
            for frame, original in zip(row["stack"], reversed(stack)):
                for key in ("address", "module", "module_pdb", "token", "il_offset"):
                    self.assertEqual(frame[key], original[key])
                if "generation" in frame:
                    load = native[frame["generation"]]
                    self.assertIn(load["name"], ("Method/LoadVerbose", "Method/Load"))
                    self.assertEqual(load["process_index"], event["process_index"])
                    self.assertLess(load["time_qpc"], event["time_qpc"])
                    method = load["payload"]
                    self.assertEqual(frame["token"], method["MethodToken"])
                    delta = frame["address"] - method["MethodStartAddress"]
                    self.assertTrue(0 <= delta < method["MethodSize"])
        maker, submit, child, resume = map(int, (self.root / "tasks.log").read_text().split())
        self.assertEqual(len({maker, submit, child, resume}), 4)
        launch = self.query(name="TaskScheduled/Send", task=child)[0]
        run = self.query(name="TaskExecute/Start", task=child)[0]
        end = self.query(name="TaskExecute/Stop", task=child)[0]
        self.assertEqual((launch["creating_task"], launch["originating_task"]), (maker, submit))
        self.assertNotEqual(launch["worker"], run["worker"])
        self.assertEqual(run["links"][0]["to"]["task"], child)
        self.assertEqual(run["scheduled_event"], launch["event_id"])
        self.assertEqual(run["scheduling_worker"], launch["worker"])
        self.assertEqual(end["task_start_event"], run["event_id"])
        self.assertFalse(end["exceptional"])
        for row in (launch, run, end):
            raw_event = native[row["event_id"]]
            self.assertEqual(row["native"]["payload"], raw_event["payload"])
            self.assertEqual(row["worker"], raw_event["thread"])
            self.assertEqual(row["time_qpc"], raw_event["time_qpc"])
        self.assertEqual(
            run["schedule_to_start_ns"],
            native[run["event_id"]]["time_ns"] - native[launch["event_id"]]["time_ns"],
        )
        self.assertEqual(
            end["task_execution_elapsed_ns"],
            native[end["event_id"]]["time_ns"] - native[run["event_id"]]["time_ns"],
        )
        edges = self.run_op(
            "query", id=self.rid, source=self.source,
            query=dict(op="relations", where=dict(task_phase="scheduled"), to={"task": child}),
        )["rows"]
        self.assertTrue(all(r["scope"]["context"] == run["context"] for r in edges))
        self.assertCountEqual(
            [r["link"]["from"] for r in edges if r["link"]["type"] != "reported identifier"],
            [{"task": maker}, {"task": submit}, {"worker": launch["worker"]}],
        )
        child_samples = self.query(kind="eventpipe.sample", execution_task=child)
        self.assertTrue(child_samples)
        self.assertTrue(all(r["worker"] == run["worker"] for r in child_samples))
        self.assertTrue(all(r["links"][0]["authority"] == "derived" for r in child_samples))
        unlinked = [
            r for r in source if any("Probe.Unlinked" in (f["name"] or "") for f in r["stack"])
        ]
        self.assertTrue(unlinked)
        self.assertTrue(all("execution_task" not in r for r in unlinked))
        wait = self.query(task_phase="wait requested", awaited_task=child)[0]
        resumed = self.query(task_phase="wait end", awaited_task=child)[0]
        self.assertEqual((wait["originating_task"], wait["wait_behavior"]), (submit, "synchronous"))
        self.assertEqual(resumed["wait_start_event"], wait["event_id"])
        self.assertEqual(resumed["task_wait_elapsed_ns"], resumed["time_ns"] - wait["time_ns"])
        waiting = self.query(
            kind="eventpipe.sample", worker=wait["worker"],
            time_ns={"gt": wait["time_ns"], "lt": resumed["time_ns"]},
        )
        self.assertTrue(waiting)
        self.assertTrue(all(r.get("execution_task") == submit for r in waiting))
        delayed = self.query(wait_behavior="asynchronous", continuation_task=resume)[0]
        self.assertNotEqual(delayed["awaited_task"], resume)
        for r in self.query(task_phase="wait end", awaited_task=delayed["awaited_task"]):
            self.assertNotIn("task_wait_elapsed_ns", r)
        scheduled = self.query(task_phase="continuation scheduled")[0]
        continued = self.query(
            task_phase="continuation start", continuation_id=scheduled["continuation_id"]
        )[0]
        self.assertEqual(continued["continuation_scheduled_event"], scheduled["event_id"])
        self.assertNotIn("task", continued)
        self.assertTrue(
            self.query(limit=1, name="GC/AllocationTick", trigger_object_bytes={"min": 65536})
        )
        self.assertTrue(self.query(limit=1, name="GC/RestartEEStart", pause_ns={"gt": 0}))
        self.assertTrue(all("pause_ns" not in r for r in self.query(name="GC/Stop")))
        raw_only = self.record("coreclr.eventpipe", argv, "raw")
        self.assertEqual([a["format"] for a in raw_only["originals"]], ["nettrace"])


if __name__ == "__main__":
    unittest.main()
