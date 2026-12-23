"""End-to-end checks against the distributed binary in isolated projects."""

import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target" / "debug" / ("hunin.exe" if os.name == "nt" else "hunin")


class Client(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.project = self.root / "store"
        self.identity = self.run_op("init")["project"]

    def run_op(self, op, *, reject=False, **args):
        result = subprocess.run(
            [str(BIN), "--project", str(self.project), "--json", op, "-"],
            input=json.dumps(args),
            capture_output=True,
            text=True,
            timeout=30,
        )
        if reject:
            self.assertNotEqual(result.returncode, 0, result.stdout)
            return result.stderr
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        return json.loads(result.stdout)

    def wait(self, handle):
        item = self.run_op("wait", id=handle, timeout_ms=10000)
        self.assertFalse(item.get("timed_out"), item)
        return item


class Workspace(Client):
    def test_external_delivery_selection_and_backup(self):
        rows = [{"value": v, "unit": "ns", "event_id": i} for i, v in enumerate([2, 30, 4])]
        r = self.run_op("contribute", request="one", source="api", rows=rows[:2], close=False)
        first = self.run_op("query", id=r["id"], limit=1)
        self.assertTrue(first["provisional"])
        self.run_op("contribute", request="two", id=r["id"], source="api", rows=rows[1:])
        tail = self.run_op("query", id=r["id"], cursor=first["cursor"])
        self.assertEqual(tail["revision"], first["revision"])
        self.assertEqual([x["value"] for x in tail["rows"]], [30])
        self.run_op("query", reject=True, id=r["id"], cursor=first["cursor"], query={"op": "total"})
        total = self.run_op("query", id=r["id"], query={"op": "total"})
        self.assertEqual(total["rows"][0]["value"], 36)
        self.assertEqual(total["result"]["reported"], 4)
        scope = self.run_op("remove_preview", id=r["id"])
        sel = self.run_op(
            "save", request="save", id=r["id"], revision=first["revision"], query={}, title="early"
        )
        self.run_op("remove", request="old", preview=scope, id=r["id"], reject=True)
        self.assertEqual(len(self.run_op("get", id=sel["id"])["result"]["rows"]), 2)
        self.run_op("investigate", request="link", links=[sel["id"]], title="latency")
        scope = self.run_op("remove_preview", id=r["id"])
        self.run_op("remove", request="fresh", preview=scope, id=r["id"])
        for op in ["get", "history"]:
            self.run_op(op, id=sel["id"], reject=True)

    def test_portability(self):
        original = self.root / "a.json"
        original.write_bytes(b'[{"value":9007199254740993}]')
        before = self.run_op("status")
        check = self.run_op("inspect", path=str(original), format="json")
        self.assertEqual(before, self.run_op("status"))
        original.write_bytes(b"[]")
        self.run_op(
            "import",
            request="stale",
            path=str(original),
            format="json",
            sha256=check["sha256"],
            reject=True,
        )
        raw = b'[{"value":9007199254740993}]'
        original.write_bytes(raw)
        r = self.run_op(
            "import", request="file", path=str(original), format="json", sha256=check["sha256"]
        )
        original.unlink()
        output = self.root / "export"
        export = dict(id=r["id"], artifact=r["original"]["id"], path=str(output), request="out")
        receipt = self.run_op("export", **export)
        self.assertEqual(raw, output.read_bytes())
        self.assertEqual(receipt, self.run_op("export", **export))
        bundle = self.root / "portable.json"
        self.run_op("export", request="bundle", id=r["id"], path=str(bundle))
        self.project = self.root / "other"
        self.run_op("init")
        self.run_op("status", project=self.identity, reject=True)
        restored = self.run_op("restore", path=str(bundle), request="restore")
        self.assertEqual(
            self.run_op("query", id=restored["id"])["rows"][0]["value"], 9007199254740993
        )

    @unittest.skipIf(os.name == "nt", "uses a POSIX workload")
    def test_retries_and_preparation(self):
        job = self.root / "job.sh"
        job.write_text('echo "$1" >> log\nsleep 0.12\n')
        plan = dict(
            argv=["/bin/bash" if sys.platform == "darwin" else "/bin/sh", str(job), "A"],
            cwd=str(self.root),
            sources=["process"],
        )
        preview = self.run_op("preview", plan=plan)
        job.write_text(job.read_text() + "# revised")
        self.run_op("record", request="stale", plan=plan, preview=preview, reject=True)
        log = self.root / "log"
        self.assertFalse(log.exists())
        with concurrent.futures.ThreadPoolExecutor(2) as pool:
            a, b = pool.map(lambda _: self.run_op("record", request="race", plan=plan), range(2))
        self.assertEqual(a["id"], b["id"])
        self.assertEqual(self.wait(a["id"])["status"], "complete")
        self.assertEqual(self.run_op("record", request="race", plan=plan)["id"], a["id"])
        self.assertEqual(self.run_op("request", request="race")["current_status"], "complete")
        self.assertEqual(log.read_text(), "A\n")
        changed = dict(
            plan, argv=["/bin/bash" if sys.platform == "darwin" else "/bin/sh", str(job), "B"]
        )
        self.run_op("record", request="race", plan=changed, reject=True)
        method = dict(
            cases=[dict(name="A", plan=plan), dict(name="B", plan=changed, warmups=1)],
            checks=[dict(field="stdout", equals="unexpected", due="trial")],
        )
        exp = self.run_op("experiment", method=method, request="pair")
        outcome = self.wait(exp["id"])
        self.assertEqual(outcome["summary"]["next"], 1)
        self.assertEqual(log.read_text(), "A\nA\n")
        method["checks"][0]["equals"] = ""
        preview = self.run_op("schedule", method=method)
        exp = self.run_op("experiment", request="allowed", method=method, preview=preview)
        outcome = self.wait(exp["id"])
        self.assertEqual(outcome["status"], "complete", outcome)
        self.assertEqual(log.read_text(), "A\nA\nA\nB\nB\n")

    def test_rolling_borrowed_target(self):
        plan = dict(pid=os.getpid(), interval_ms=15, duration_ms=3000, rolling={"max_rows": 20})
        handle = self.run_op("record", request="rolling", plan=plan)["id"]
        try:
            self.run_op("query", id=handle, reject=True)
            time.sleep(0.4)
            live = self.run_op("monitor", id=handle)
            self.assertGreater(live["evictions"], 0)
            save = self.run_op(
                "control",
                id=handle,
                request="save",
                action="save",
                start_ns=0,
                end_ns=live["last_ns"] + 1,
            )
            saved = self.wait(save["id"])["outcome"]
            self.assertEqual(saved["coverage"], "partial")
            self.run_op("control", id=handle, request="kill", action="terminate", reject=True)
        finally:
            self.run_op("control", id=handle, request="stop", action="stop")
            self.wait(handle)
        self.assertGreater(len(self.run_op("query", id=saved["recording"])["rows"]), 0)


class Profiles(Client):
    @unittest.skipUnless(shutil.which("go"), "requires Go")
    def test_three_contributions(self):
        guide = self.run_op("sdk", language="go")
        for path, content in guide["files"].items():
            (self.root / path).write_text(content)
        subprocess.run(guide["build"], cwd=self.root, check=True)
        plan = dict(guide["plan"], cwd=str(self.root))
        rec = self.run_op("record", request="one", plan=plan)["id"]
        result = self.wait(rec)
        self.assertEqual(result["status"], "complete", result)
        self.assertEqual(
            {check["name"]: check["passed"] for check in result["summary"]["checks"]},
            {"stdout": True, "sdk.checksum": True, "exit_code": True},
        )
        self.assertGreater(self.run_op("query", id=rec, source="process")["result"]["included"], 0)
        events = self.run_op("query", id=rec, source="sdk")["rows"]
        self.assertEqual([e["value"] for e in events if e["name"] == "checksum"], [1777])
        file = self.root / "original.pprof"
        original = result["originals"][0]
        self.run_op("export", id=rec, artifact=original["id"], path=str(file), request="export")
        self.assertEqual(hashlib.sha256(file.read_bytes()).hexdigest(), original["sha256"])
        imported = self.run_op("import", path=str(file), format="pprof", request="again")["id"]
        for unit in ["samples/count", "cpu/nanoseconds"]:
            query = dict(op="ranking", measure=unit)
            a = self.run_op("query", id=rec, source="go.cpu", query=query)
            b = self.run_op("query", id=imported, query=query)
            self.assertGreater(a["result"]["total"], 0)
            self.assertEqual(a["result"]["total"], b["result"]["total"])
            self.assertIn("measuredLoop", json.dumps(a["rows"]))
        top = subprocess.check_output(["go", "tool", "pprof", "-top", str(file)], text=True)
        self.assertIn("measuredLoop", top)


if __name__ == "__main__":
    unittest.main()
