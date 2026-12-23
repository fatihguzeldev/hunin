"""Break one runtime profiler, preserving the process and SDK from the same launch."""

import os
from pathlib import Path
import shutil
import tempfile
import unittest

from matrix import cli, prepare, profile_evidence
from repeated import require


# All probes are built in new temporary directories. Write the execution PID
# separately at program entry and in the function expected in the profile.
def customize(runtime, files, argv):
    if runtime in ("python", "pypy"):
        files["probe.py"] = """import os, sys
with open("starts","a") as f: print(os.getpid(),file=f)
if os.environ["CONTROL_FAILURE"] == "1":
    sys._current_frames = None
""" + files["probe.py"].replace(
            "def measured_work():",
            """def measured_work():
    with open("entries","a") as f: print(os.getpid(),file=f)""",
        )
    elif runtime == "ruby":
        files["probe.rb"] = """File.open("starts","a") { |f| f.puts Process.pid }
if ENV['CONTROL_FAILURE'] == '1'
  ObjectSpace.each_object(TracePoint) { |t| t.disable if t.enabled? }
end
""" + files["probe.rb"].replace(
            "def measured;", 'def measured; File.open("entries","a") { |f| f.puts Process.pid };'
        )
    elif runtime == "php":
        files["probe.php"] = (
            files["probe.php"]
            .replace(
                "<?php",
                """<?php
file_put_contents('starts',getmypid()."\\n",FILE_APPEND);
if (getenv('CONTROL_FAILURE') === '1') xdebug_stop_function_monitor();
""",
            )
            .replace(
                "function measured(){",
                'function measured(){ file_put_contents("entries",getmypid()."\\n",FILE_APPEND);',
            )
        )
    elif runtime == "java":
        files["Probe.java"] = (
            files["Probe.java"]
            .replace(
                "static void measured() {",
                """static void mark(String file) throws Exception {
        java.nio.file.Files.writeString(java.nio.file.Path.of(file),
            ProcessHandle.current().pid()+"\\n", java.nio.file.StandardOpenOption.CREATE,
            java.nio.file.StandardOpenOption.APPEND);
    }
    static void measured() throws Exception { mark("entries");""",
            )
            .replace(
                "public static void main(String[] args) throws Exception {",
                """public static void main(String[] args) throws Exception {
        mark("starts");
        if ("1".equals(System.getenv("CONTROL_FAILURE"))) {
            var own = jdk.jfr.FlightRecorder.getFlightRecorder().getRecordings();
            if (own.size() != 1 || !"java.jfr".equals(own.get(0).getDestination().getFileName().toString()))
                throw new IllegalStateException("expected one fixture recording");
            own.get(0).close();
        }""",
            )
        )
    elif runtime == "csharp":
        files["Probe.cs"] = """Fixture.Mark("starts");
if (System.Environment.GetEnvironmentVariable("CONTROL_FAILURE") == "1") {
    string path = System.Environment.GetEnvironmentVariable("DOTNET_EventPipeOutputPath")!;
    if (System.IO.Path.GetFileName(path) != "clr.nettrace") throw new System.Exception();
    System.IO.File.Move(path, path + ".withheld");
}
""" + files["Probe.cs"].replace(
            "static class Fixture {",
            """static class Fixture {
    public static void Mark(string name) {
        System.IO.File.AppendAllText(name, System.Environment.ProcessId + "\\n");
    }""",
        ).replace(
            "public static void Measured() {", 'public static void Measured() { Mark("entries");'
        )
    else:
        raise ValueError(runtime)


def verify(runtime, profile, customize, *, function=None, settings=None):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        cli(root, "init")
        base, _ = prepare(root, runtime, "default", customize=customize)
        base.update(mode="prepared", sources=["process", "sdk", profile], interval_ms=125)
        if settings:
            base.update(settings)
        if function:
            base["function"] = function
        pids = []
        for damage in (False, True):
            plan = dict(base, env={"CONTROL_FAILURE": str(int(damage))})
            review = cli(root, "preview", plan=plan)
            require(review["admissible"], review["sources"])
            require(review["effects"]["launches"] == 1, review["effects"])
            if not damage:
                require(not (root / "starts").exists(), "preview started work")
            rid = cli(
                root, "record", request="damage" if damage else "intact", plan=plan, preview=review
            )["id"]
            item = cli(root, "wait", id=rid, timeout_ms=30000)
            report = item["summary"]
            execution = report["execution"]
            pid = execution["pid"]
            pids.append(str(pid))
            for name in ("starts", "entries"):
                require((root / name).read_text().splitlines() == pids, (runtime, name, pids))
            require(execution["exited"] and execution["exit_code"] == 0, execution)
            require(execution["stdout"].strip() == "1777", execution)
            require(all(c["passed"] for c in report["checks"]), report["checks"])
            contributions = {r["id"]: r for r in report["sources"]}
            if profile == "hotspot.jfr":
                artifacts = {f["format"]: f for f in item["originals"]}
                converted = artifacts["jfr-json"]
                require(artifacts["jfr"]["size"] > 0, artifacts)
                require(
                    converted["required_event"] == {"type": "jdk.Shutdown", "observed": not damage},
                    converted,
                )
                require(
                    converted["interpretation"] == ("partial" if damage else "complete"),
                    converted,
                )
                if damage:
                    path = str(root / "partial.json")
                    cli(root, "export", id=rid, artifact=converted["id"], path=path, request="dump")
                    passive = cli(root, "import", path=path, format="jfr-json", request="passive")
                    require(passive["status"] == "complete", passive)
                    require("required_event" not in passive["original"], passive)
                    # Restoring the entire recording carries the original
                    # condition and outcome solely as historical evidence.
                    bundle = str(root / "pack.json")
                    cli(root, "export", id=rid, path=bundle, request="pack")
                    restored = cli(root, "restore", path=bundle, request="copy")
                    require(restored["historical_status"] == "partial", restored)
                    copy = cli(root, "get", id=restored["id"])
                    original = next(a for a in copy["originals"] if a["format"] == "jfr-json")
                    require("required_event" not in original, original)
                    require(
                        original["historical"]["required_event"] == converted["required_event"],
                        original,
                    )
            for source in ("process", "sdk"):
                require(contributions[source]["status"] == "complete", contributions[source])
                rows = cli(root, "query", id=rid, source=source, limit=1000)["rows"]
                require(
                    rows
                    and all(r["pid"] == pid and r["target"] == execution["target"] for r in rows),
                    source,
                )
                if source == "sdk":
                    values = [r["value"] for r in rows if r["name"] == "checksum"]
                    require(values == [sum(range(60)) + 7], values)
                else:
                    for metric in ("cpu_time", "resident_memory"):
                        stamps = {
                            r["time_ns"]
                            for r in rows
                            if r["name"] == metric and r["value"] is not None
                        }
                        require(len(stamps) >= 2, (runtime, metric))
            # A missing original can leave no fields to predicate on.
            has_rows = cli(root, "query", id=rid, source=profile, limit=1)["rows"]
            retained = profile_evidence(root, rid, profile, execution) if has_rows else None
            if damage:
                require(item["status"] == "partial", report)
                require(
                    contributions[profile]["status"] in ("failed", "partial"),
                    contributions[profile],
                )
                require(contributions[profile]["reason"], contributions[profile])
                require(retained is None, retained)
            else:
                require(item["status"] == "complete", report)
                require(contributions[profile]["status"] == "complete", contributions[profile])
                require(retained is not None, (runtime, profile))
            require((root / "starts").read_text().splitlines() == pids, "unexpected re-execution")


class Disruption(unittest.TestCase):
    def test_python(self):
        verify("python", "python.wall", customize)

    @unittest.skipUnless(shutil.which("pypy3"), "PyPy required")
    def test_pypy(self):
        verify("pypy", "python.wall", customize)

    @unittest.skipUnless(shutil.which("ruby"), "CRuby required")
    def test_ruby(self):
        verify("ruby", "ruby.calls", customize, function="measured")

    @unittest.skipUnless(os.environ.get("HUNIN_XDEBUG"), "Xdebug required")
    def test_php(self):
        verify(
            "php",
            "php.calls",
            customize,
            function="measured",
            settings={"xdebug": os.environ["HUNIN_XDEBUG"]},
        )

    @unittest.skipUnless(shutil.which("jfr") and shutil.which("javac"), "JDK with JFR required")
    def test_java(self):
        verify(
            "java",
            "hotspot.jfr",
            customize,
            settings={"jfr_tool": str(Path(shutil.which("jfr")).resolve())},
        )

    @unittest.skipUnless(
        os.name == "posix" and os.environ.get("HUNIN_TRACE_EXPORT"),
        "Unix EventPipe converter required",
    )
    def test_csharp(self):
        verify(
            "csharp",
            "coreclr.eventpipe",
            customize,
            settings={"eventpipe_tool": os.environ["HUNIN_TRACE_EXPORT"]},
        )


if __name__ == "__main__":
    unittest.main()
