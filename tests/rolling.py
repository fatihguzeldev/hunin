"""Real rolling collection, late observations, overlapping saves and wraparound."""

import json
import os
import sys
import time
import unittest
from collections import Counter

from workspace import Client, ROOT


class Rolling(Client):
    def test_rolling_capacity_is_checked_before_launch(self):
        start = self.root / "started"
        plan = dict(
            argv=[sys.executable, "-c", "open('started','w').close()"],
            cwd=str(self.root),
            rolling={"max_bytes": 1},
            sources=["process"],
        )
        self.run_op("preview", plan=plan, reject=True)
        self.run_op("record", plan=plan, request="too-small", reject=True)
        self.assertFalse(start.exists())
        limits = self.run_op("discover", source="process")["rolling"]
        plan["rolling"]["max_bytes"] = limits["max_bytes"]["minimum"]
        self.assertTrue(self.run_op("preview", plan=plan)["admissible"])
        self.assertFalse(start.exists())

    @unittest.skipUnless(sys.platform == "linux", "Linux perf event selection")
    def test_monitor_previews_selected_counters_and_units(self):
        plan = dict(
            pid=os.getpid(),
            sources=["hardware"],
            linux_events=["sw_cpu_clock", "sw_page_faults"],
            rolling={},
        )
        source = self.run_op("preview", plan=plan)["sources"][0]
        self.assertEqual(
            source["monitoring"]["metrics"], {"sw_cpu_clock": "ns", "sw_page_faults": "count"}
        )
        plan["linux_events"] = [dict(name="cycles", privilege_filter=p) for p in ("kernel", "user")]
        source = self.run_op("preview", plan=plan)["sources"][0]
        counters = source["monitoring"]["counters"]
        self.assertEqual([c["privilege_filter"] for c in counters], ["kernel", "user"])
        self.assertTrue(all(c["name"] == "cycles" for c in counters))

    @unittest.skipUnless(sys.implementation.name == "cpython", "requires tracemalloc")
    def test_discover_and_follow_python_memory_before_exit(self):
        source = "python.memory"
        inventory = self.run_op("discover", source=source)
        script = self.root / "gc_probe.py"
        script.write_text(
            "import gc, time, pathlib\n"
            "items = bytearray(2 * 1024 * 1024)\n"
            "del items\n"
            "gc.collect()\n"
            "pathlib.Path('collected').touch()\n"
            "deadline = time.monotonic() + 10\n"
            "while not pathlib.Path('release').exists() and time.monotonic() < deadline:\n"
            "    time.sleep(0.01)\n"
        )
        plan = dict(
            mode="prepared",
            argv=[sys.executable, str(script)],
            cwd=str(self.root),
            sources=["process", source],
            rolling={},
        )
        preview = self.run_op("preview", plan=plan)
        self.owner = self.run_op("record", request="observe", plan=plan)["id"]
        self.addCleanup(self.release)
        live = self.follow(
            lambda item: (
                (self.root / "collected").exists()
                and any(
                    row["name"] == "traced_peak" and row["value"] >= 2 << 20
                    for row in item["metrics"].values()
                )
            )
        )
        rows = {m["name"]: m for m in live["metrics"].values() if m["source"] == source}
        self.assertEqual(set(rows), {"gc_duration", "traced_live", "traced_peak"})
        self.assertGreater(rows["traced_peak"]["value"] - rows["traced_live"]["value"], 1 << 20)
        self.assertEqual(rows["traced_peak"]["freshness"], "unknown")
        self.assertEqual(rows["traced_live"]["unit"], "bytes")
        self.assertEqual(rows["gc_duration"]["unit"], "ns")
        self.assertEqual(rows["gc_duration"]["freshness"], "unknown")
        self.assertEqual(rows["gc_duration"]["scope"], "python_interpreter")
        self.assertNotIn("stack", rows["traced_live"])
        offer = inventory["sources"][0]["monitoring"]
        reviewed = next(s for s in preview["sources"] if s["id"] == source)
        self.assertEqual(offer, reviewed["monitoring"])
        self.assertEqual(
            preview["rolling"]["max_rows"], inventory["rolling"]["max_rows"]["default"]
        )
        for name, row in rows.items():
            self.assertEqual(offer["metrics"][name], row["unit"])

    def start(self, capacity=270):
        plan = dict(
            mode="prepared",
            argv=[sys.executable, str(ROOT / "tests/fixtures/rolling.py")],
            cwd=str(self.root),
            sources=["process", "python.wall"],
            interval_ms=20,
            rolling=dict(max_rows=capacity),
        )
        self.owner = self.run_op("record", request="observe", plan=plan)["id"]
        self.addCleanup(self.release)
        self.follow(
            lambda live: (
                (self.root / "ready").exists()
                and live["sources"]["python.wall"]["available_rows"] >= 6
            )
        )

    def release(self):
        if (self.root / "release").exists():
            return
        (self.root / "hold").unlink(missing_ok=True)
        (self.root / "release").touch()
        self.wait(self.owner)

    def follow(self, predicate):
        deadline = time.monotonic() + 6
        while True:
            time.sleep(0.04)
            try:
                live = self.run_op("monitor", id=self.owner)
            except AssertionError as error:
                if "no live monitoring data" in str(error) and time.monotonic() < deadline:
                    continue
                raise
            if predicate(live):
                return live
            self.assertLess(time.monotonic(), deadline, live)

    def save(self, request, start, end, failure=None):
        pending = self.run_op(
            "control", action="save", id=self.owner, request=request, start_ns=start, end_ns=end
        )
        outcome = self.run_op(
            "wait", id=pending["id"], timeout_ms=10000, expected_exit=int(bool(failure))
        )["outcome"]
        if failure:
            self.assertEqual(outcome["status"], "failed")
            self.assertIn(failure, outcome["reason"])
            self.assertNotIn("recording", outcome)
        else:
            self.assertEqual(outcome["status"], "saved", outcome)
            return outcome["recording"]

    def samples(self, rid, **kwargs):
        return self.run_op("query", id=rid, source="python.wall", limit=1000, **kwargs)["rows"]

    def test_overlapping_stacks_match_source_after_wrap_and_quota_failure(self):
        self.start()
        # Start after both workers have entered their measured code.
        start = self.run_op("monitor", id=self.owner)["last_ns"] + 1
        live = self.follow(
            lambda live: live["sources"]["python.wall"]["last_ns"] >= start + 300_000_000
        )
        self.assertFalse(live["evictions"])
        end = live["sources"]["python.wall"]["last_ns"]
        windows = [(start, end - 80_000_000), (start + 80_000_000, end)]
        a = self.save("left", *windows[0])
        b = self.save("right", *windows[1])
        combined = dict(id=a, also=[b], source="python.wall", limit=1000)
        rank = dict(op="ranking", leaf="blocked")
        before = self.run_op("query", **combined, query=rank)
        wrapped = self.follow(lambda live: live["first_ns"] > end)
        self.assertGreater(wrapped["sources"]["python.wall"]["evictions"], 0)
        self.assertEqual(wrapped["available_rows"], wrapped["max_rows"])
        self.save("expired", *windows[0], failure="no observations retained")
        used = self.run_op("space")["used_bytes"]
        self.run_op("quota", request="limit", quota_bytes=used + (80 << 10))
        self.save("full", wrapped["first_ns"], wrapped["last_ns"], failure="quota")
        self.run_op("quota", request="space", quota_bytes=used + (8 << 20))
        self.release()
        self.assertEqual({a, b, self.owner}, {r["id"] for r in self.run_op("status")["recordings"]})
        self.assertEqual(self.run_op("get", id=self.owner)["originals"], [])
        raw = [json.loads(line) for line in (self.root / "witness").read_text().splitlines()]
        rounds = json.loads((self.root / "rounds").read_text())
        tids = set(json.loads((self.root / "ready").read_text()))
        selected = {}
        reported = 0
        origins = {}
        for rid, (lo, hi) in zip((a, b), windows):
            saved = self.run_op("get", id=rid)
            self.assertEqual(saved["summary"]["interval"], [lo, hi])
            self.assertEqual(saved["originals"], [])
            rows = self.samples(rid)
            zero = rows[0]["clock_origin_ns"]
            expected = [r for r in raw if lo <= r["source_ns"] - zero < hi]
            self.assertEqual(len(rows), len(expected))
            for row, source in zip(rows, expected):
                self.assertEqual(row["time_ns"], source["source_ns"] - zero)
                self.assertEqual(source, {k: row[k] for k in source})
                seq = source["sequence"]
                self.assertEqual(origins.setdefault(seq, row["_origin"]), row["_origin"])
                if source["native_tid"] in tids:
                    self.assertEqual(source["stack"][-1]["name"], "blocked")
                    selected[seq] = source
                    reported += 1
        # Audit timestamps independently bracket each measurement, even
        # when several workers share a single sweep.
        per_stamp = Counter(r["source_ns"] for r in selected.values())
        stamps = sorted(per_stamp)
        self.assertGreater(len(stamps), 5)
        self.assertEqual(set(per_stamp.values()), {2})
        for left, right in zip(stamps, stamps[1:]):
            self.assertEqual(sum(left <= t < right for t in rounds), 1)
        self.assertGreater(reported, len(selected))
        self.assertEqual(before["result"]["measure"], "wall/count")
        self.assertEqual(before["result"]["total"], len(selected))
        self.assertEqual(before["rows"], self.run_op("query", **combined, query=rank)["rows"])
        for population, count in [("events", len(selected)), ("rows", reported)]:
            answer = self.run_op(
                "query",
                **combined,
                query=dict(op="distribution", leaf="blocked", population=population),
            )
            self.assertEqual(answer["result"]["included"], count)
            self.assertEqual(answer["rows"][0]["sum"], count)

        copied = []
        for rid in (a, b):
            path = str(self.root / rid)
            self.run_op("export", id=rid, request="pack-" + rid, path=path)
            copied.append(self.run_op("restore", request="read-" + rid, path=path)["id"])
        moved = dict(combined, id=copied[0], also=copied[1:])
        restored = self.run_op("query", **moved, query=rank)
        self.assertEqual(restored["result"]["total"], len(selected))
        self.assertEqual(restored["result"]["reported"], reported)
        local = {row["_origin"] for row in self.samples(a)}
        imported = {row["_origin"] for row in self.samples(copied[0])}
        self.assertTrue(local.isdisjoint(imported))

    def test_delayed_sample_changes_coverage_only(self):
        self.start()
        # The sampler timestamps a round before _current_frames. Block that
        # call, then save through a later process reading before unblocking.
        (self.root / "hold").touch()
        paused = self.follow(lambda _live: (self.root / "paused").exists())
        ready = self.follow(
            lambda live: live["sources"]["process"]["last_ns"] > paused["last_ns"] + 40_000_000
        )
        end = ready["sources"]["process"]["last_ns"] + 1
        rid = self.save("early", 0, end)
        original = self.run_op("get", id=rid)
        self.assertNotIn("late_omission", original["summary"])
        fixed = self.samples(rid)
        (self.root / "hold").unlink()
        self.follow(lambda live: live["sources"]["python.wall"]["last_ns"] > end)
        later = self.save("later", 0, end)
        extra = self.samples(later)[len(fixed) :]
        self.assertGreaterEqual(len(extra), 3)
        for row in extra:
            self.assertLess(row["time_ns"], end)
            self.assertGreaterEqual(row["received_ns"], end)
        current = self.run_op("get", id=rid)
        summary = current["summary"]
        self.assertEqual(summary["late_omission"]["membership"], "inside")
        self.assertEqual(summary["late_omission"]["source"], "python.wall")
        self.assertEqual(summary["coverage"], "partial")
        self.assertEqual(summary["selected_sources"]["python.wall"]["coverage"], "partial")
        self.assertEqual(summary["rows"], original["summary"]["rows"])
        self.assertEqual(self.samples(rid), fixed)
        old = self.run_op("get", id=rid, revision=original["version"])
        self.assertEqual(old["summary"], original["summary"])
        self.assertEqual(
            {rid, later, self.owner}, {r["id"] for r in self.run_op("status")["recordings"]}
        )


if __name__ == "__main__":
    unittest.main()
