"""Compare process counters against a separate SDK reader in the same execution."""

import errno
import os
import subprocess
import sys
import unittest
from pathlib import Path

from workspace import ROOT, Client


@unittest.skipUnless(sys.platform in ("darwin", "linux"), "requires libproc or perf_event_open")
class Hardware(Client):
    @unittest.skipUnless(sys.platform == "linux", "Linux PMU definitions")
    def test_native_event_inventory_and_missing_pmu(self):
        offer = self.run_op("discover", source="hardware")
        profile = offer["host"]["profile_sources"]
        self.assertEqual(len(profile["events"]), 10 + 7 * 3 * 2)
        root = Path("/sys/bus/event_source/devices")
        if root.is_dir():
            for path in root.iterdir():
                if not os.access(path / "type", os.R_OK):
                    continue
                native = profile["pmus"]["devices"][path.name]
                self.assertEqual(native["event_type"], int((path / "type").read_text()))
                for kind in ("events", "format"):
                    for field in (path / kind).glob("*"):
                        if field.is_file() and os.access(field, os.R_OK):
                            self.assertEqual(native[kind][field.name], field.read_text().strip())
        launches = self.root / "launches"
        plan = {
            "argv": [sys.executable, "-c", f"open({str(launches)!r},'a').write('x')"],
            "sources": ["hardware", "process"],
            "linux_events": [{"pmu": "hunin_absent_pmu", "name": "instructions"}],
        }
        review = self.run_op("preview", plan=plan)
        self.assertFalse(review["admissible"])
        self.assertIn("hunin_absent_pmu", review["sources"][0]["reason"])
        self.run_op("record", request="blocked", plan=plan, reject=True)
        self.assertFalse(launches.exists())
        plan["sources"][0] = {"id": "hardware", "optional": True}
        item = self.wait(self.run_op("record", request="optional", plan=plan)["id"])
        self.assertEqual(launches.read_text(), "x")
        self.assertEqual(item["summary"]["sources"][0]["status"], "unavailable")

    def test_same_work_different_branch_order_and_locality(self):
        exe = self.root / "cpu"
        subprocess.run(
            [
                "cc",
                "-O2",
                "-Wall",
                "-Werror",
                str(ROOT / "tests/fixtures/cpu_events.c"),
                "-o",
                str(exe),
            ],
            check=True,
        )
        for branch, scatter in [(0, 0), (1, 0), (0, 1), (1, 1)]:
            with self.subTest(branch=branch, scatter=scatter):
                self.observe(exe, branch, scatter)

    def observe(self, exe, branch, scatter):
        linux = sys.platform == "linux"
        sources = ["process", {"id": "hardware", "optional": True}]
        plan = {
            "argv": [str(exe), str(branch), str(scatter)],
            "sources": sources,
            "interval_ms": 15,
            "checks": {"exit_code": 0},
        }
        if linux:
            sources.append({"id": "linux.perf", "optional": True})
            plan.update(
                linux_events=[
                    {"name": "cycles", "group": "ipc"},
                    {"name": "instructions", "group": "ipc"},
                    "branches",
                    "branch_misses",
                    "l1d_read_misses",
                ],
                linux_sample={"event": "cycles", "period": 1000000},
            )
        rid = self.run_op("record", request=f"work-{branch}-{scatter}", plan=plan)["id"]
        item = self.wait(rid)
        execution = item["summary"]["execution"]
        self.assertEqual(execution["exit_code"], 0, execution)
        checksum, left, right, error, cycles, instructions, enabled, running = map(
            int, execution["stdout"].split()
        )
        n = 1 << 21
        self.assertEqual((checksum, left, right), (6 * n * (n - 1) // 2, 3 * n, 3 * n))
        self.assertGreater(len(self.run_op("query", id=rid, source="process")["rows"]), 1)
        rows = self.run_op("query", id=rid, source="hardware", limit=1000)["rows"]
        self.assertTrue(rows, item["summary"]["sources"])

        def by_name(key):
            return [r for r in rows if r["name"] == key]

        if linux:
            events = {r.get("event", r["name"]) for r in rows}
            self.assertEqual(
                events, {"cycles", "instructions", "branches", "branch_misses", "l1d_read_misses"}
            )
            perf = item["summary"]["sources"][2]["sampling"]
            self.assertEqual((perf["event"]["name"], perf["period"]), ("cycles", 1000000))
            for row in self.run_op("query", id=rid, source="linux.perf", limit=1000)["rows"]:
                if row["kind"] == "sample":
                    self.assertEqual(
                        (row["name"], row["requested_period_events"]), ("cycles", 1000000)
                    )
                    self.assertNotIn("period_ns", row)
                    self.assertGreater(row["period_events"], 0)
            for row in by_name("counter_unavailable"):
                if row["errno"] in (errno.EPERM, errno.EACCES):
                    self.assertEqual(row["status"], "access denied")
                    self.assertNotIn("value", row)
            if error and not by_name("cycles"):
                denied = [r for r in by_name("counter_unavailable") if r["event"] == "cycles"]
                self.assertTrue(denied or by_name("counter_unscheduled"))
                return
            self.assertLessEqual(running, enabled)
            for row in by_name("cycles"):
                self.assertEqual(row["group_values"]["cycles"], row["value"])
                self.assertGreater(row["running_ns"], 0)
                self.assertEqual(row["group_size"], 2)
                self.assertFalse(row["scaled"])
            if error or not running or running != enabled:
                return
        for name, reference in [("cycles", cycles), ("instructions", instructions)]:
            sample = by_name(name)
            if not reference or len(sample) < 2:
                self.assertTrue(by_name("counter_unavailable") or by_name("counter_unscheduled"))
                continue
            if linux and any(r["multiplexed"] for r in sample):
                continue
            observed = sample[-1]["value"] - sample[0]["value"]
            # The recording brackets the C loop with two sleeps. It also
            # includes the reader's calls and part of the setup and shutdown.
            self.assertGreaterEqual(observed, reference * 0.98, (name, reference, observed))
        if not linux and cycles and instructions:
            ratio = self.run_op(
                "query",
                id=rid,
                source="hardware",
                query={
                    "op": "ratio",
                    "where": {"name": "cycles"},
                    "field": "paired_instructions",
                    "denominator": "value",
                    "counter": {"continuous": True, "extended": True},
                    "denominator_counter": {"continuous": True, "extended": True},
                },
            )["rows"][0]
            self.assertGreater(ratio["value"], 0)


if __name__ == "__main__":
    unittest.main()
