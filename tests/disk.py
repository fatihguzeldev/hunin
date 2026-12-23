"""Bracket system-wide storage counters while doing known application I/O."""

import os
from pathlib import Path
import plistlib
import subprocess
import sys
import time
import unittest

from workspace import Client

LINUX = sys.platform == "linux"


def native():
    if not LINUX:
        raw = subprocess.check_output(
            [
                "/usr/sbin/ioreg",
                "-r",
                "-d",
                "1",
                "-c",
                "IOBlockStorageDriver",
                "-k",
                "Statistics",
                "-a",
            ],
            timeout=10,
        )
        devices = {}
        for obj in plistlib.loads(raw):
            stats = obj["Statistics"]
            devices[obj["IORegistryEntryID"]] = {
                "reads": stats["Operations (Read)"],
                "writes": stats["Operations (Write)"],
                "read_bytes": stats["Bytes (Read)"],
                "write_bytes": stats["Bytes (Write)"],
                "write_latency_ns": stats["Latency Time (Write)"],
                "read_total_ns": stats["Total Time (Read)"],
            }
        return devices
    devices = {}
    # diskstats also includes individual partitions. Only compare whole devices.
    for line in Path("/proc/diskstats").read_text().splitlines():
        major, minor, name, *words = line.split()
        path = Path("/sys/block") / name
        if not path.is_dir():
            continue
        try:
            sequence = (path / "diskseq").read_text().strip()
        except OSError:
            sequence = "unknown"
        devices[f"{name}:{major}:{minor}:{sequence}"] = dict(
            reads=int(words[0]),
            writes=int(words[4]),
            read_bytes=int(words[2]) * 512,
            write_bytes=int(words[6]) * 512,
            write_ms=int(words[7]),
            weighted_io_ms=int(words[10]),
        )
    return devices


@unittest.skipUnless(sys.platform in ("linux", "darwin"), "requires block device counters")
class Storage(Client):
    @unittest.skipUnless(LINUX, "sysfs disk gauge")
    def test_live_gauges_for_a_late_source_are_per_device(self):
        if not Path("/proc/diskstats").is_file():
            self.skipTest("diskstats unavailable")
        devices = set(native())
        if not devices:
            self.skipTest("no visible whole devices")
        plan = dict(
            pid=os.getpid(), sources=["process"], duration_ms=8000, interval_ms=100, rolling={}
        )
        rid = self.run_op("record", request="observe", plan=plan)["id"]
        try:
            until = time.monotonic() + 5
            while self.run_op("get", id=rid).get("work", {}).get("state") != "observing":
                self.assertLess(time.monotonic(), until)
                time.sleep(0.02)
            change = self.run_op(
                "control", id=rid, action="add_source", source="linux.disk", request="join"
            )
            self.assertEqual(self.wait(change["id"])["status"], "applied")
            while True:
                report = self.run_op("monitor", id=rid)
                gauges = [r for r in report["metrics"].values() if r["source"] == "linux.disk"]
                if gauges:
                    break
                self.assertLess(time.monotonic(), until, report["sources"])
                time.sleep(0.05)
            self.assertEqual(len(gauges), len({r["device"] for r in gauges}))
            self.assertEqual(len(gauges), min(128, len(devices)))
            for gauge in gauges:
                self.assertIn(gauge["device"], devices)
                self.assertEqual(gauge["name"], "disk_in_flight")
                self.assertEqual(gauge["unit"], "requests")
                self.assertEqual(gauge["scope"], "system")
                self.assertTrue(gauge["target"].startswith("linux:boot:"))
        finally:
            self.run_op("control", id=rid, action="stop", request="finish")
            self.wait(rid)

    def test_storage_scope(self):
        source = "linux.disk" if LINUX else "macos.disk"
        if LINUX and not Path("/proc/diskstats").is_file():
            self.skipTest("diskstats unavailable")
        before = native()
        if not before:
            self.skipTest("no visible whole devices")
        plan = dict(pid=os.getpid(), sources=["process"], duration_ms=1800, interval_ms=250)
        rid = self.run_op("record", request="storage", plan=plan)["id"]
        try:
            until = time.monotonic() + 3
            while self.run_op("get", id=rid).get("work", {}).get("state") != "observing":
                self.assertLess(time.monotonic(), until)
                time.sleep(0.02)
            change = self.run_op(
                "control", id=rid, action="add_source", source=source, request="join"
            )
            applied = self.wait(change["id"])
            self.assertEqual(applied["status"], "applied", applied)
            data = bytes(range(256)) * 4096
            with (self.root / "payload").open("x+b", buffering=0) as file:
                self.assertEqual(file.write(data), len(data))
                os.fsync(file.fileno())
                for _ in range(2):
                    self.assertEqual(os.pread(file.fileno(), len(data) + 1, 32), data[32:])
        finally:
            self.wait(rid)
        after = native()
        rows = self.run_op("query", id=rid, source=source, limit=1000)["rows"]
        seen = set()
        snapshots = set()
        for row in rows:
            self.assertEqual(row["_generation"], change["id"])
            self.assertEqual(row["scope"], "system")
            self.assertNotIn("pid", row)
            self.assertEqual(row["target"], row["host_id"])
            self.assertEqual(row["time_bounds"], [row["read_start_ns"], row["time_ns"]])
            if row["name"] == "disk_incomplete":
                self.assertTrue(row["reason"])
                continue
            seen.add(row["name"])
            if row["name"] == "disk_in_flight":
                self.assertEqual(row["quantity"], "gauge")
                self.assertGreaterEqual(row["value"], 0)
                continue
            snapshots.add(row["time_ns"])
            self.assertEqual(row["quantity"], "cumulative")
            self.assertEqual(row["units"]["write_bytes"], "bytes")
            self.assertNotIn("in_flight", row)
            key = str(row["device"]) if LINUX else row["registry_id"]
            # Concurrent I/O and caching preclude equality with application bytes.
            for field, start in before[key].items():
                self.assertLessEqual(start, row[field], (key, field))
                self.assertLessEqual(row[field], after[key][field], (key, field))
        self.assertIn("disk_counters", seen)
        self.assertGreater(len(snapshots), 1)
        if LINUX:
            self.assertIn("disk_in_flight", seen)


if __name__ == "__main__":
    unittest.main()
