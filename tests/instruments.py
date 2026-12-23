"""Opt-in live Xcode tests. Profile only these throwaway workloads."""

import subprocess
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
            "complete",
            str([(r["id"], r["reason"]) for r in report["summary"]["sources"]])
            + str([(a["format"], a.get("reason")) for a in report["originals"]]),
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
        rows = self.run_op("query", id=rid, source="macos.instruments", limit=1000)[
            "rows"
        ]
        self.assertEqual(rows[0]["kind"], "instruments.ready")
        if report["summary"]["execution"]["released_ns"]:
            self.assertLessEqual(
                rows[0]["time_ns"], report["summary"]["execution"]["released_ns"]
            )
        return rows[1:]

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

    def test_time(self):
        self.cpu("time")

    def test_system(self):
        self.cpu("system")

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
