"""Independent work entries and readiness failures inside real prepared programs."""

import os
import shutil
import subprocess
import sys
import unittest

from workspace import Client, ROOT


class Readiness(Client):
    def withdrawal(self, source, argv, **options):
        # Both requests run the same checked script. Only the second permits
        # the helper to withdraw, after rolling back any partial setup.
        entries = self.root / "entries"
        for optional in (False, True):
            if entries.exists():
                entries.unlink()
            plan = dict(
                mode="prepared",
                argv=argv,
                cwd=str(self.root),
                interval_ms=500,
                preparation_ms=30_000,
                checks={
                    "stdout": "1777\r\n"
                    if os.name == "nt" and source.startswith("python.")
                    else "1777\n",
                    "exit_code": 0,
                },
                sources=["process", dict(id=source, optional=optional)],
                **options,
            )
            review = self.run_op("preview", plan=plan)
            self.assertTrue(review["admissible"], review["sources"])
            self.assertFalse(entries.exists())
            self.assertTrue(review["sources"][1]["hold_before_work"])
            rid = self.run_op("record", plan=plan, preview=review, request=f"{source}-{optional}")[
                "id"
            ]
            item = self.run_op("wait", id=rid, timeout_ms=25_000, expected_exit=int(not optional))
            report = item["summary"]
            execution = report["execution"]
            self.assertEqual(len(report["sources"]), 2, report)
            process, helper = report["sources"]
            self.assertEqual(execution["released"], optional, report)
            self.assertTrue(execution["exited"])
            self.assertEqual(item["cleanup"]["status"], "released")
            self.assertEqual(helper["observations"], 0)
            self.assertFalse(item["originals"])
            self.assertEqual("release_authorized_at" in item["work"], optional)
            if optional:
                self.assertEqual(item["status"], "complete", report)
                self.assertEqual(process["status"], "complete")
                self.assertEqual(helper["status"], "unavailable")
                self.assertEqual(helper["unavailable_at"], "preparation")
                self.assertTrue(helper["reason"])
                self.assertEqual(entries.read_text(), str(execution["pid"]) + "\n")
            else:
                self.assertEqual(item["status"], "failed")
                self.assertFalse(entries.exists())

    def test_python(self):
        custom = self.root / "sitecustomize.py"
        custom.write_text("""import os, sys, threading
from pathlib import Path
def blocked(*args):
    Path("order").write_text(str(Path(os.environ["HUNIN_READY"]).exists()))
    raise RuntimeError("fixture denied setup")
if os.environ["BLOCK"]=="wall":
    threading.Thread.start=blocked
elif os.environ["BLOCK"]=="calls":
    threading.setprofile=blocked
elif os.environ["BLOCK"]=="cprofile":
    def active(*args): pass
    sys.setprofile(active)
""")
        path = self.root / "work.py"
        path.write_text("""import os, sys
if os.environ["BLOCK"] == "cprofile":
    assert sys.getprofile().__name__=="active"
else:
    assert sys.getprofile() is None
if os.environ["BLOCK"] == "memory":
    import tracemalloc
    assert tracemalloc.is_tracing()
with open("entries","a") as f: print(os.getpid(),file=f)
print(1777)
""")
        for mode in ["wall", "calls", "cprofile", "memory"]:
            with self.subTest(mode=mode):
                env = dict(PYTHONPATH=str(self.root), BLOCK=mode)
                if mode == "memory":
                    env["PYTHONTRACEMALLOC"] = "1"
                extra = dict(function="work") if mode == "calls" else {}
                self.withdrawal(
                    "python." + mode,
                    [sys.executable, str(path)],
                    env=env,
                    inputs=[str(custom)],
                    **extra,
                )
                if mode in ["wall", "calls"]:
                    self.assertEqual((self.root / "order").read_text(), "False")

    @unittest.skipUnless(shutil.which("ruby"), "CRuby required")
    def test_ruby(self):
        custom = self.root / "deny.rb"
        custom.write_text("""def decline
  File.write('order',File.exist?(ENV.fetch('HUNIN_READY')).to_s)
  raise ThreadError, 'fixture denied setup'
end
if ENV.fetch('BLOCK') == 'wall'
  def Thread.new(*args); decline; end
else
  class TracePoint
    def enable(*args); decline; end
  end
end
""")
        script = self.root / "work.rb"
        script.write_text("File.open('entries', 'a') { |f| f.puts Process.pid }; puts 1777\n")
        for mode in ["wall", "calls"]:
            with self.subTest(mode=mode):
                env = dict(RUBYOPT="-r./deny.rb", BLOCK=mode)
                extra = dict(function="work") if mode == "calls" else {}
                self.withdrawal(
                    "ruby." + mode, ["ruby", str(script)], env=env, inputs=[str(custom)], **extra
                )
                self.assertEqual((self.root / "order").read_text(), "false")

    @unittest.skipUnless(os.getenv("HUNIN_XDEBUG"), "Xdebug required")
    def test_php(self):
        script = self.root / "work.php"
        script.write_text("""<?php
file_put_contents("entries",getmypid() . "\\n", FILE_APPEND);
echo "1777\\n";
""")
        self.withdrawal(
            "php.calls",
            ["php", str(script)],
            env=dict(XDEBUG_MODE="off"),
            function="work",
            xdebug=os.environ["HUNIN_XDEBUG"],
        )

    @unittest.skipUnless(shutil.which("node"), "Node required")
    def test_node_inspector_callback_cannot_release_after_preload(self):
        preload = self.root / "deferred.cjs"
        preload.write_text("""const Session = require('node:inspector').Session;
const original = Session.prototype.post;
Session.prototype.post = function (method, options, callback) {
  if (method === 'HeapProfiler.startSampling') return setImmediate(() => callback(null, {}));
  return original.call(this,method,options,callback);
};
""")
        script = self.root / "work.cjs"
        script.write_text(
            "require('node:fs').appendFileSync('entries', process.pid+'\\n'); console.log(1777);"
        )
        self.withdrawal(
            "node.memory",
            ["node", str(script)],
            env=dict(NODE_OPTIONS="--require=./deferred.cjs"),
            inputs=[str(preload)],
        )

    @unittest.skipUnless(shutil.which("go"), "Go required")
    def test_go_profile_and_sdk_failures_are_independent(self):
        guide = self.run_op("sdk", language="go")
        guide["files"]["probe.go"] = (ROOT / "tests/fixtures/readiness.go").read_text()
        for name, body in guide["files"].items():
            (self.root / name).write_text(body)
        subprocess.run(guide["build"], cwd=self.root, check=True, timeout=120)
        starts, entries = [], []
        for failure in ("busy", "corrupt", "sdk"):
            for optional in (False, True):
                bad = "sdk" if failure == "sdk" else "go.cpu"
                other = "go.cpu" if failure == "sdk" else "sdk"
                plan = dict(
                    guide["plan"],
                    cwd=str(self.root),
                    env=dict(FAIL=failure),
                    interval_ms=50,
                    checks=dict(exit_code=0, stdout="1777\n"),
                    sources=["process", other, dict(id=bad, optional=optional)],
                )
                rid = self.run_op("record", plan=plan, request=f"{failure}-{optional}")["id"]
                held = failure == "busy" and not optional
                item = self.run_op("wait", id=rid, timeout_ms=25_000, expected_exit=int(held))
                report = item["summary"]
                execution = report["execution"]
                owner = str(execution["pid"])
                starts.append(owner)
                if not held:
                    entries.append(owner)
                self.assertEqual((self.root / "starts").read_text().splitlines(), starts)
                actual = self.root / "entries"
                self.assertEqual(
                    actual.read_text().splitlines() if actual.exists() else [], entries
                )
                self.assertEqual(execution["released"], not held)
                if held:
                    self.assertEqual(item["status"], "failed")
                    continue
                self.assertEqual(item["status"], "complete" if optional else "partial", report)
                self.assertEqual(execution["stdout"], "1777\n")
                process, good, missing = report["sources"]
                self.assertEqual(process["status"], "complete")
                rows = self.run_op("query", id=rid, source="process", limit=1000)["rows"]
                self.assertTrue(
                    all(
                        row["pid"] == int(owner) and row["target"] == execution["target"]
                        for row in rows
                    )
                )
                for metric in ("cpu_time", "resident_memory"):
                    stamps = {
                        r["time_ns"] for r in rows if r["name"] == metric and r["value"] is not None
                    }
                    self.assertGreaterEqual(len(stamps), 2, metric)
                self.assertEqual(good["status"], "complete")
                self.assertNotEqual(missing["status"], "complete")
                if failure == "busy":
                    untouched = subprocess.check_output(
                        ["go", "tool", "pprof", "-raw", "prior.pprof"],
                        cwd=self.root,
                        text=True,
                        timeout=30,
                    )
                    self.assertIn("main.measured", untouched)
                    self.assertEqual(item["originals"], [])
                elif failure == "corrupt":
                    self.assertEqual(item["originals"][0]["interpretation"], "unavailable")
                else:
                    self.assertEqual(item["originals"][0]["interpretation"], "complete")
                    samples = self.run_op(
                        "query",
                        id=rid,
                        source="go.cpu",
                        query=dict(where=dict(kind="pprof.sample"), anywhere="main.measured"),
                        limit=1,
                    )
                    self.assertTrue(samples["rows"])
                if failure != "sdk":
                    rows = self.run_op("query", id=rid, source="sdk")["rows"]
                    self.assertEqual(
                        [(row["pid"], row["value"]) for row in rows], [(int(owner), 1777)]
                    )


if __name__ == "__main__":
    unittest.main()
