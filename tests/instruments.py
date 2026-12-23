"""Opt-in live Xcode tests. Profile only these throwaway workloads."""

import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import unittest
from unittest.mock import patch
from xml.parsers import expat
from xml.etree import ElementTree
import zipfile

from workspace import Client


@unittest.skipUnless(sys.platform == "darwin", "uses Darwin notifications")
class Lifecycle(Client):
    def simulated_tool(self, mode):
        # A disposable recorder can change its executable or withhold the
        # readiness handshake, neither of which is safe to test with Xcode.
        binary = self.root / "usr/bin/xctrace"
        binary.parent.mkdir(parents=True)
        binary.write_text(
            f"#!{sys.executable}\nmode={mode!r}\n"
            + """import ctypes, os, signal, sys
from pathlib import Path
args = sys.argv
exe = Path(__file__)
if args[1] != "record":
    (exe.parent / "exported").touch()
    sys.exit(1)
signal.signal(signal.SIGINT, lambda *_: sys.exit(0))
trace = Path(args[args.index("--output") + 1])
trace.mkdir()
(trace / "original").write_bytes(os.urandom(2 << 20) if mode == "quota" else b"owned trace")
if mode == "replace":
    new = exe.with_suffix(".next")
    new.write_text("#!/bin/sh\\ntouch '" + str(exe.parent / "replaced") + "'\\n")
    new.chmod(0o700)
    os.replace(new, exe)
if mode == "moved":
    staged = Path.cwd()
    staged.rename(staged.with_suffix(".old"))
    staged.mkdir()
    (staged / "unrelated").touch()
if mode not in ("unready", "quota", "moved"):
    name = args[args.index("--notify-tracing-started") + 1]
    assert ctypes.CDLL(None).notify_post(name.encode()) == 0
signal.pause()
"""
        )
        binary.chmod(0o700)
        child = subprocess.Popen(
            [sys.executable, "-c", "import time; print('ready', flush=True); time.sleep(20)"],
            stdout=subprocess.PIPE,
        )
        self.addCleanup(child.wait, timeout=3)
        self.addCleanup(child.terminate)
        with child.stdout:
            self.assertEqual(child.stdout.readline(), b"ready\n")
        with patch.dict(os.environ, {"DEVELOPER_DIR": str(self.root), "TMPDIR": str(self.root)}):
            plan = dict(pid=child.pid, duration_ms=800, sources=["macos.instruments"])
            rid = self.run_op("record", plan=plan, request="record")["id"]
            item = self.wait(rid)
        self.assertEqual(item["status"], "stopped")
        self.assertIsNone(child.poll())
        self.assertFalse((binary.parent / "exported").exists())
        self.assertFalse((binary.parent / "replaced").exists())
        if mode in ("quota", "moved"):
            self.assertEqual(item["summary"]["sources"][0]["status"], "failed")
            self.assertFalse(item["originals"])
            return item
        self.assertEqual(item["summary"]["sources"][0]["status"], "partial")
        self.assertEqual([a["format"] for a in item["originals"]], ["instruments-trace-zip"])
        self.assertFalse(Path(item["work"]["instruments"]["directory"]).exists())
        return item

    def test_unverified_target_has_no_projections(self):
        item = self.simulated_tool("unready")
        self.assertIn("never observed ready", item["summary"]["sources"][0]["reason"])

    def test_replaced_tool_cannot_export(self):
        item = self.simulated_tool("replace")
        self.assertIn("changed since preview", item["summary"]["sources"][0]["reason"])

    def test_replaced_directory_is_untouched(self):
        item = self.simulated_tool("moved")
        trace = item["cleanup"]["instruments"]
        self.assertEqual(trace["status"], "unconfirmed")
        self.assertIn("directory changed", trace["reason"])
        directory = Path(trace["directory"])
        self.assertEqual([p.name for p in directory.iterdir()], ["unrelated"])
        self.assertEqual(
            (directory.with_suffix(".old") / "run.trace/original").read_bytes(), b"owned trace"
        )

    def test_unpublished_archive_is_recoverable(self):
        self.run_op("quota", request="limit", quota_bytes=1 << 20)
        item = self.simulated_tool("quota")
        self.assertEqual(item["cleanup"]["status"], "retained")
        info = item["cleanup"]["instruments"]
        self.assertEqual(
            info["directory_identity"], item["work"]["instruments"]["directory_identity"]
        )
        directory = Path(info["directory"])
        self.assertEqual(directory.parent.resolve(), self.root.resolve())
        self.assertEqual(directory.stat().st_mode & 0o777, 0o700)
        total = sum(p.stat().st_size for p in directory.rglob("*") if p.is_file())
        self.assertEqual(info["size"], total)
        self.assertEqual(self.run_op("space")["cleanup"]["last_reported_instruments_bytes"], total)
        self.run_op("quota", request="more", quota_bytes=16 << 20)
        archive = info["archive"]
        path = directory / archive["file"]
        with zipfile.ZipFile(path) as bundle:
            self.assertEqual(
                bundle.read("run.trace/original"), (directory / "run.trace/original").read_bytes()
            )
        self.assertEqual(archive["sha256"], hashlib.sha256(path.read_bytes()).hexdigest())
        args = dict(path=str(path), late_for=item["id"], format=archive["format"], request="keep")
        self.run_op("import", reject=True, sha256="0" * 64, **args)
        saved = self.run_op("import", sha256=archive["sha256"], **args)
        self.assertEqual(saved["original"]["sha256"], archive["sha256"])
        self.assertEqual(self.run_op("get", id=item["id"])["version"], item["version"])


@unittest.skipUnless(sys.platform == "darwin", "Xcode instruments required")
class Instruments(Client):
    def test_table_request_requires_an_owner_and_bounded_names(self):
        plan = dict(argv=[sys.executable, "-V"], sources=["macos.instruments"])
        for value in ([], ["a", "a"], [""], ["x\n"], [3], ["a" * 257], list("abcdefghi")):
            self.run_op("preview", reject=True, plan=dict(plan, instruments_tables=value))
        plan.update(sources=["process"], instruments_tables=["time-profile"])
        self.run_op("preview", reject=True, plan=plan)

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
        if "instruments_tables" in plan:
            self.assertEqual(preview["effects"]["instruments"]["tables"], plan["instruments_tables"])
            self.assertTrue(preview["effects"]["instruments"]["shared_activity"])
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

        for schema in plan.get("instruments_tables", []):
            inventory = self.run_op(
                "query", id=rid, artifact=artifacts["instruments-toc"]["id"],
                query={"where": {"kind": "instruments.provider", "name": schema}},
            )["rows"]
            self.assertTrue(inventory[0]["table_index"])
            self.assertEqual(inventory[0]["native"]["schema"], schema)
            self.assertTrue(table_id(schema))
        if "instruments_tables" in plan:
            self.assertEqual(sum("time-profile" in a.get("tables", []) for a in report["originals"]), 1)

        rows = self.run_op(
            "query",
            id=rid,
            source="macos.instruments",
            artifact=table_id(
                "gpu-counter-value" if mode == "metal" else "time-profile"
            ),
            # Metal exports several unordered tables in a single original.
            # Select the counter table before requesting the first page.
            query={"where": {"table": "gpu-counter-value"}} if mode == "metal" else {},
            limit=500,
        )["rows"]
        if mode == "counters":
            provider = self.run_op(
                "query",
                id=rid,
                artifact=artifacts["instruments-toc"]["id"],
                query={"where": {"name": "kdebug-counters-with-time-sample"}},
            )["rows"][0]
            self.assertEqual(provider["mode"], "sampling")
            if "sample-rate-micro-seconds" in provider["native"]:
                self.assertEqual(
                    provider["nominal_period_ns"],
                    int(provider["native"]["sample-rate-micro-seconds"]) * 1000,
                )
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
            for metric in named:
                if metric["native"].get("core"):
                    self.assertEqual(metric["core_type"], metric["native"]["core"])
            tables = {t for a in report["originals"] for t in a.get("tables", [])}
            for table in ("CoreTypeByThread", "CoreTypeByProcess", "MetricAggregationForProcess"):
                if table not in tables:
                    continue
                observed = self.run_op(
                    "query", id=rid, artifact=table_id(table), limit=500
                )["rows"]
                for row in observed:
                    if row["kind"] == "instruments.table":
                        continue
                    expected = "thread" if table == "CoreTypeByThread" else "process"
                    self.assertEqual(row["scope"], expected)
                    if "is-precise" in row["native"]:
                        self.assertEqual(row["is_precise"], row["native"]["is-precise"] == "1")
                    if table == "MetricAggregationForProcess":
                        self.assertNotIn("value", row)
                        self.assertEqual(
                            row["reported_integer"], int(row["native"]["metric-value-int"])
                        )
                        self.assertEqual(
                            row["reported_decimal"], float(row["native"]["metric-value-double"])
                        )
                    if "core-ratios" in row["native"]:
                        ratios = list(map(int, row["native"]["core-ratios"].split()))
                        self.assertEqual(row["core_ratios"], ratios)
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
            self.check_scheduler(rid, table_id("thread-state"))
            logical = self.run_op(
                "query", id=rid, artifact=table_id("FsSyscall"),
                query={
                    "op": "total", "field": "logical_write_bytes",
                    "where": {"logical_write_bytes": {"gt": 0}, "native.path": "tmp"},
                },
            )["rows"][0]
            self.assertEqual(logical["unit"], "bytes")
            self.assertEqual(logical["total"], 4 * (4096 if os.getenv("HUNIN_STRESS_IO") else 15))
            if os.getenv("HUNIN_STRESS_IO"):
                self.transfer_system(report)
        return rows

    def check_scheduler(self, rid, artifact):
        path = self.root / "thread-state.xml"
        self.run_op("export", id=rid, artifact=artifact, path=str(path), request="scheduler")
        xml = ElementTree.parse(path)
        refs = {node.get("id"): node for node in xml.iter() if node.get("id")}

        def deref(node):
            return refs.get(node.get("ref"), node)

        columns = [node.text for node in xml.findall("./node/schema/col/mnemonic")]
        expected = []
        running = 0
        for row in xml.findall("./node/row"):
            cells = dict(zip(columns, map(deref, row), strict=True))
            if cells["state"].text == "Running":
                running += int(cells["duration"].text)
            waker = cells["made-runnable-by-thread"]
            if waker.tag == "thread":
                expected.append(
                    (int(deref(waker.find("tid")).text), int(deref(cells["thread"].find("tid")).text))
                )
        total = self.run_op(
            "query", id=rid, artifact=artifact,
            query={"op": "total", "field": "running_ns", "where": {"state": "Running"}},
        )["rows"][0]
        self.assertGreater(running, 0)
        self.assertEqual((total["total"], total["unit"]), (running, "ns"))
        self.assertTrue(expected)
        query = dict(id=rid, artifact=artifact, query={"op": "relations"}, limit=1000)
        actual = []
        while True:
            page = self.run_op("query", **query)
            for row in page["rows"]:
                link = row["link"]
                if link["type"] == "made_runnable":
                    actual.append((link["from"]["worker"], link["to"]["worker"]))
            if not page.get("cursor"):
                break
            query["cursor"] = page["cursor"]
        self.assertCountEqual(expected, actual)

    def transfer_system(self, report):
        def count(recording, artifact):
            # An aggregate with one citation per system call can exceed
            # the page budget. Check the full population of a paged query.
            result = self.run_op(
                "query", id=recording, artifact=artifact, query={"op": "rows"}, limit=1
            )
            self.assertEqual(result["result"]["included"], result["result"]["total_rows"])
            row = result["rows"][0]
            field = self.run_op("read", id=recording, row=row["_row"], pointer="/schema")
            self.assertEqual(json.loads(base64.b64decode(field["base64"])), row["schema"])
            found = self.run_op("status", search=row["_row"])["recordings"]
            self.assertEqual([r["id"] for r in found], [recording])
            return result["result"]["total_rows"]

        largest = max(
            (a for a in report["originals"] if a["format"] == "instruments-xml"),
            key=lambda a: a["delivery"]["rows"],
        )
        rows = count(report["id"], largest["id"])
        self.assertEqual(rows, largest["delivery"]["rows"])
        path = self.root / "system.hunin"
        saved = self.run_op("export", id=report["id"], path=str(path), request="system")
        self.assertEqual(saved["status"], "complete", saved)
        self.assertEqual(saved["encoding"], "hunin.recording/3-stream")
        self.assertGreater(saved["size"], 64 << 20)
        print(
            f"system transfer {saved['size']} bytes, {len(report['originals'])} originals, "
            f"{largest['tables']} {rows} rows",
            flush=True,
        )
        with path.open("rb") as data:
            digest = hashlib.sha256()
            for block in iter(lambda: data.read(1 << 20), b""):
                digest.update(block)
        self.assertEqual(saved["sha256"], digest.hexdigest())
        self.project = self.root / "copy"
        self.run_op("init")
        restored = self.run_op("restore", request="restore", path=str(path), sha256=saved["sha256"])
        path.unlink()
        item = self.run_op("get", id=restored["id"])
        copies = {a["historical"]["artifact"]: a for a in item["originals"]}
        self.assertEqual(len(copies), len(report["originals"]))
        for original in report["originals"]:
            local = copies[original["id"]]
            for field in ("sha256", "size", "format", "source"):
                self.assertEqual(local[field], original[field])
            if "delivery" in original:
                self.assertEqual(local["projected_rows"], original["delivery"]["rows"])
        copied = copies[largest["id"]]
        self.assertEqual(rows, count(item["id"], copied["id"]))
        raw = self.root / "reopened.xml"
        self.run_op("export", id=item["id"], artifact=copied["id"], path=str(raw), request="raw")
        self.assertEqual(hashlib.sha256(raw.read_bytes()).hexdigest(), largest["sha256"])
        # Count native XML rows independently, without using the projection.
        native = 0

        def row(tag, _):
            nonlocal native
            if tag == "row":
                native += 1

        parser = expat.ParserCreate()
        parser.StartElementHandler = row
        with raw.open("rb") as source:
            parser.ParseFile(source)
        self.assertEqual(native, rows)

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
            **({"instruments_tables": ["time-profile", "process-info"]} if mode == "time" else {}),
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
