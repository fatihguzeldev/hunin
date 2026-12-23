"""Opt-in live Xcode tests. Profile only these throwaway workloads."""

import subprocess
import os
import sys
import time
import unittest
import zipfile

from workspace import Client


@unittest.skipUnless(sys.platform == "darwin", "Xcode instruments required")
class Instruments(Client):
    def capture(self, mode, /, **kw):
        plan = dict(
            instruments=mode,
            cwd=str(self.root),
            preparation_ms=30000,
            interval_ms=200,
            **kw,
        )
        if "pid" in plan:
            plan.pop("cwd")
        preview = self.run_op("preview", plan=plan)
        self.assertTrue(preview["admissible"], preview["sources"])
        self.assertEqual(preview["effects"]["instruments"]["mode"], mode)
        rid = self.run_op("record", plan=plan, preview=preview, request="start")["id"]
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            report = self.run_op("get", id=rid)
            if report["status"] not in (
                "queued",
                "starting",
                "active",
                "closing",
                "running",
                "reserved",
            ):
                break
            time.sleep(0.2)
        self.assertEqual(
            report["status"],
            "stopped" if "pid" in plan else "complete",
            str([(r["id"], r["reason"]) for r in report["summary"]["sources"]])
            + str(
                [
                    (a["format"], a["size"], a.get("tables"), a.get("reason"))
                    for a in report["originals"]
                ]
            ),
        )
        self.assertEqual(
            next(
                s
                for s in report["summary"]["sources"]
                if s["id"] == "macos.instruments"
            )["status"],
            "complete",
            str(report["summary"]["sources"])[:2000],
        )
        artifacts = {a["format"]: a for a in report["originals"]}
        self.assertIn("instruments-toc", artifacts)
        archive = self.root / "archive.zip"
        self.run_op(
            "export",
            request="archive",
            id=rid,
            artifact=artifacts["instruments-trace-zip"]["id"],
            path=str(archive),
        )
        with zipfile.ZipFile(archive) as bundle:
            self.assertTrue(any(f.startswith("run.trace/") for f in bundle.namelist()))
        self.assertIn("metal-xml" if mode == "metal" else "instruments-xml", artifacts)
        source = next(
            s for s in report["summary"]["sources"] if s["id"] == "macos.instruments"
        )
        ready = source["first_delivery_ns"]
        if report["summary"]["execution"]["released_ns"]:
            self.assertLessEqual(ready, report["summary"]["execution"]["released_ns"])

        def table_id(name):
            return next(
                a["id"] for a in report["originals"] if name in a.get("tables", [])
            )

        rows = self.run_op(
            "query",
            id=rid,
            source="macos.instruments",
            artifact=table_id(
                "gpu-counter-value" if mode == "metal" else "time-profile"
            ),
            limit=500,
        )["rows"]
        if mode == "counters":
            raw = self.run_op(
                "query",
                id=rid,
                source="macos.instruments",
                artifact=table_id("kdebug-counters-with-time-sample"),
                limit=100,
            )["rows"]
            self.assertTrue(
                any(
                    r.get("counter_values")
                    and r.get("core_index") is not None
                    and r.get("worker")
                    and r.get("thread_pid") == report["summary"]["execution"]["pid"]
                    for r in raw
                )
            )
            named = self.run_op(
                "query",
                id=rid,
                artifact=table_id("MetricTableForThread"),
                query={"op": "rows", "where": {"kind": "instruments.metric"}},
                limit=500,
            )["rows"]
            self.assertTrue(
                any(
                    r["name"] == "cycle" and r["value"] > 0 and r["unit"] == "cycles"
                    for r in named
                )
            )
            self.assertTrue(
                any(
                    r["unit"] == "fraction" and r["native"].get("metric-display-name")
                    for r in named
                )
            )
        if mode == "system":
            for table in ("context-switch", "thread-state", "syscall"):
                result = self.run_op(
                    "query",
                    id=rid,
                    source="macos.instruments",
                    artifact=table_id(table),
                    query={
                        "op": "rows",
                        "where": {"schema": table, "kind": "instruments.event"},
                    },
                    limit=1,
                )
                self.assertTrue(result["rows"], table)
        return rows

    def cpu(self, mode):
        workload = self.root / "work.py"
        workload.write_text("""import time
for i in range(15):
    with open('tmp', 'w') as f: f.write('work')
end=time.monotonic()+0.35
while time.monotonic()<end:
    sum(range(500))
print(1777)
""")
        if os.getenv("HUNIN_STRESS_IO") and mode == "system":
            workload.write_text(
                workload.read_text().replace(
                    "for i in range(15):",
                    "for i in range(4096):",
                )
            )
        rows = self.capture(
            mode,
            argv=[sys.executable, str(workload)],
            sources=["python.wall", "macos.instruments"],
            checks=dict(stdout="1777\n"),
            **{"mode": "prepared"},
        )
        self.assertTrue(
            any(
                r["kind"] == "instruments.sample" and r.get("stack") and r["value"] > 0
                for r in rows
            )
        )

    def test_counters(self):
        self.cpu("counters")

    def test_time(self):
        self.cpu("time")

    def test_system(self):
        self.cpu("system")

    def test_attach(self):
        child = subprocess.Popen(
            [
                sys.executable,
                "-c",
                "import time\nprint('started',flush=True)\nend=time.monotonic()+60\nwhile time.monotonic()<end: sum(range(500))",
            ],
            stdout=subprocess.PIPE,
        )
        try:
            with child.stdout:
                self.assertEqual(child.stdout.readline(), b"started\n")
            rows = self.capture(
                "time", pid=child.pid, duration_ms=6000, sources=["macos.instruments"]
            )
            self.assertTrue(
                any(r.get("pid") == child.pid and r.get("stack") for r in rows)
            )
            self.assertIsNone(child.poll())
        finally:
            if child.poll() is None:
                child.terminate()
            child.wait(timeout=5)

    def test_metal(self):
        sdk = self.run_op("sdk", language="metal")
        for name, source in sdk["files"].items():
            (self.root / name).write_text(source)
        subprocess.run(sdk["build"], cwd=self.root, timeout=90, check=True)
        plan = sdk["plan"]
        plan["sources"].append("macos.instruments")
        rows = self.capture("metal", **plan)
        self.assertTrue(rows)
        self.assertTrue(
            any(r.get("kind") == "gpu.metric" for r in rows),
            str({r.get("table") for r in rows}),
        )


if __name__ == "__main__":
    unittest.main()
