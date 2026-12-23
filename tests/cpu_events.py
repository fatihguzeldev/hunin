"""Compare process counters against a separate SDK reader in the same execution."""

import errno
import os
import re
import subprocess
import sys
import unittest
from pathlib import Path

from workspace import ROOT, Client


@unittest.skipUnless(sys.platform in ("darwin", "linux"), "requires libproc or perf_event_open")
class Hardware(Client):
    @unittest.skipUnless(sys.platform == "linux", "Linux perf software events")
    def test_software_event_inventory_and_minor_fault_reader(self):
        profile = self.run_op("discover", source="hardware")["host"]["profile_sources"]
        events = profile["software_events"]
        listed = {e["native"]["event"]: e["selector"] for e in events}
        listed.update({e["event"]: e["selector"] for e in profile["software_omitted"]})
        header = Path("/usr/include/linux/perf_event.h").read_text()
        for name, selector in re.findall(r"\b(PERF_COUNT_SW_\w+)\s*=\s*(\d+)", header):
            self.assertEqual(listed.get(name), int(selector), name)
        self.assertEqual(len(listed), 12)
        faults = ["sw_page_faults_min", "sw_page_faults_maj", "sw_page_faults"]
        exe = self.root / "faults"
        subprocess.run(
            [
                "cc",
                "-Wall",
                "-Werror",
                "-O2",
                str(ROOT / "tests/fixtures/perf_faults.c"),
                "-o",
                str(exe),
            ],
            check=True,
        )
        plan = dict(
            argv=[str(exe)],
            sources=[
                "process",
                dict(id="hardware", optional=True),
                dict(id="linux.perf", optional=True),
            ],
            interval_ms=30,
            linux_events=[
                *[dict(name=name, group="faults") for name in faults],
                "sw_task_clock",
                "sw_cpu_clock",
                dict(name="sw_context_switches", privilege_filter="kernel"),
            ],
            linux_sample=dict(event="sw_page_faults_min", period=16),
        )
        self.run_op("preview", plan=dict(plan, linux_events=["sw_context_switches"]), reject=True)
        review = self.run_op("preview", plan=plan)
        selected = review["sources"][1]["events"]
        self.assertTrue(all(e["event_type"] == 1 for e in selected))
        self.assertEqual(selected[-1]["privilege_filter"], "kernel")
        rid = self.run_op("record", request="faults", plan=plan, preview=review)["id"]
        summary = self.wait(rid)["summary"]
        self.assertEqual(summary["execution"]["exit_code"], 0, summary["execution"])
        pages, checksum, rusage, error, reference = map(int, summary["execution"]["stdout"].split())
        self.assertEqual(checksum, sum((i % 251) + 1 for i in range(pages)))
        self.assertGreater(rusage, 0)
        rows = self.run_op("query", id=rid, source="hardware", limit=1000)["rows"]
        self.assertEqual({r.get("event", r["name"]) for r in rows}, {e["name"] for e in selected})
        measured = [r for r in rows if r["name"] == "sw_page_faults_min"]
        samples = self.run_op("query", id=rid, source="linux.perf", limit=1000)["rows"]
        for row in rows:
            if row["name"] == "counter_unavailable":
                self.assertTrue(row["reason"])
                self.assertNotIn("value", row)
        if error and not measured:
            self.assertTrue(any(r["name"] == "counter_unavailable" for r in rows))
            self.assertTrue(summary["sources"][2]["reason"])
            return
        self.assertTrue(measured, summary["sources"])
        for clock in ("sw_task_clock", "sw_cpu_clock"):
            totals = [r for r in rows if r["name"] == clock]
            self.assertTrue(totals)
            self.assertEqual(totals[-1]["unit"], "ns")
            self.assertEqual(totals[-1]["raw_ns"], totals[-1]["value"])
        last = measured[-1]
        self.assertEqual(last["unit"], "count")
        self.assertEqual(last["group_values"]["sw_page_faults_min"], last["value"])
        # Both enclosing counters can see a few setup faults beyond the mmap writes.
        if not error and reference:
            self.assertLessEqual(abs(rusage - reference), 8)
            self.assertGreaterEqual(last["value"], reference)
        user = [s for s in samples if s["kind"] == "sample"]
        if reference >= 32 and not summary["sources"][2]["reason"]:
            self.assertTrue(user)
        for total in (s for s in samples if s["name"] == "perf_summary" and "raw_count" in s):
            # PERF_SAMPLE_PERIOD can force software events to overflow on
            # every occurrence. Keep the requested 16-event spacing.
            self.assertLessEqual(total["samples"], total["raw_count"] // 16 + 1)
        for row in user:
            self.assertEqual(row["name"], "sw_page_faults_min")
            self.assertEqual(row["requested_period_events"], 16)
            self.assertFalse(row["period_reported"])
            self.assertNotIn("period_events", row)
            self.assertNotIn("period_ns", row)

    @unittest.skipUnless(sys.platform == "linux", "Linux PMU definitions")
    def test_native_event_inventory_and_missing_pmu(self):
        offer = self.run_op("discover", source="hardware")
        profile = offer["host"]["profile_sources"]
        self.assertEqual(len(profile["events"]), 10 + 7 * 3 * 2)
        settings = profile["kernel_policy"]
        for field in ("perf_event_paranoid", "perf_event_max_stack", "perf_event_mlock_kb"):
            try:
                value = int((Path("/proc/sys/kernel") / field).read_text())
            except OSError:
                self.assertTrue(settings["unavailable"][field])
            else:
                self.assertEqual(settings["values"][field], value)
        root = Path("/sys/bus/event_source/devices")
        if root.is_dir():
            for path in root.iterdir():
                if not os.access(path / "type", os.R_OK):
                    continue
                native = profile["pmus"]["devices"][path.name]
                self.assertEqual(native["event_type"], int((path / "type").read_text()))
                for key in ("perf_event_mux_interval_ms", "nr_addr_filters"):
                    if os.access(path / key, os.R_OK):
                        self.assertEqual(native[key], (path / key).read_text().strip())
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

    @unittest.skipUnless(sys.platform == "linux", "Linux task and logical CPU filters")
    def test_logical_cpu_filters(self):
        profile = self.run_op("discover", source="hardware")["host"]["profile_sources"]
        topology = profile["topology"]
        if not topology.get("online") or "processors" not in topology:
            self.skipTest("online CPU model data unavailable")
        cpus = sorted(os.sched_getaffinity(0))[:2]
        self.assertTrue(cpus)
        events = [{"name": "cycles", "cpu": cpu} for cpu in cpus]
        plan = dict(
            argv=[
                sys.executable,
                "-c",
                "import time; time.sleep(0.2); print(sum(range(4000000))); time.sleep(0.15)",
            ],
            sources=["process", {"id": "hardware", "optional": True}],
            linux_events=events,
            interval_ms=30,
        )
        expected = {cpu: topology["processors"][f"cpu{cpu}"] for cpu in cpus}
        for model in expected.values():
            self.assertNotIn("Serial", model)
        preview = self.run_op("preview", plan=plan)
        selected = preview["sources"][1]["events"]
        self.assertEqual({e["cpu"]: e["native"]["processor"] for e in selected}, expected)
        missing = dict(plan, linux_events=[dict(name="cycles", cpu=2**31 - 1)])
        review = self.run_op("preview", plan=missing)
        self.assertTrue(review["admissible"])
        self.assertFalse(review["sources"][1]["available"])
        missing["sources"] = ["hardware"]
        self.assertFalse(self.run_op("preview", plan=missing)["admissible"])
        for invalid in [
            [dict(name="cycles", cpu=-1)],
            [
                dict(name="cycles", cpu=cpus[0], group="pair"),
                dict(name="instructions", group="pair"),
            ],
        ]:
            blocked = dict(plan, sources=["hardware"], linux_events=invalid)
            self.run_op("preview", plan=blocked, reject=True)
        rid = self.run_op("record", request="filter", plan=plan, preview=preview)["id"]
        item = self.wait(rid)
        self.assertEqual(int(item["summary"]["execution"]["stdout"]), sum(range(4000000)))
        rows = self.run_op("query", id=rid, source="hardware", limit=1000)["rows"]
        self.assertEqual({r["cpu_filter"] for r in rows}, set(cpus))
        for row in rows:
            self.assertEqual(row["scope"], "leader_thread")
            self.assertEqual(row["definition"]["native"]["processor"], expected[row["cpu_filter"]])
            if row["name"] != "cycles":
                self.assertNotIn("value", row)
                continue
            self.assertGreater(row["running_ns"], 0)
            self.assertEqual(row["unscheduled_ns"], row["enabled_ns"] - row["running_ns"])
            if row["unscheduled_ns"]:
                self.assertIsNone(row["multiplexed"])

    @unittest.skipUnless(sys.platform == "linux", "Linux CPU PMU aliases")
    def test_cpu_alias_and_raw_fields(self):
        profile = self.run_op("discover", source="hardware")["host"]["profile_sources"]
        devices = profile["pmus"].get("devices", {})
        chosen = None
        for pmu, device in devices.items():
            if not device["selectable"]:
                continue
            bindings = device["bindings"]
            self.assertEqual(set(bindings["terms"]), set(device["format"]))
            for term, layout in device["format"].items():
                declared = bindings["terms"][term]
                if "unsupported" in declared:
                    self.assertTrue(declared["unsupported"])
                    continue
                mask = 0
                for interval in layout.split(":")[1].split(","):
                    endpoints = [int(n) for n in interval.split("-")]
                    mask |= sum(1 << bit for bit in range(endpoints[0], endpoints[-1] + 1))
                self.assertEqual(int(declared["mask"], 16), mask)
                self.assertEqual(declared["bits"], mask.bit_count())
            aliases = {k for k in device["events"] if not k.endswith((".unit", ".scale"))}
            self.assertEqual(set(bindings["aliases"]), aliases)
            for name in ("cpu_cycles", "cpu-cycles", "cycles", "inst_retired", "instructions"):
                if name not in aliases:
                    continue
                text = (Path(profile["pmus"]["path"]) / pmu / "events" / name).read_text().strip()
                if re.fullmatch(r"event=(?:0x[0-9a-fA-F]+|[0-9]+)", text):
                    self.assertEqual(bindings["aliases"][name]["required_terms"], [])
                    chosen = pmu, name, text
                    break
        if not chosen:
            self.skipTest("no explicit cycle or instruction selector on a selectable CPU PMU")
        pmu, name, text = chosen
        native = dict(pmu=pmu, name=name)
        value = text.split("=")[1]
        terms = dict(event=int(value, 16 if value.startswith("0x") else 10))
        raw = dict(pmu=pmu, name="verified_raw", terms=terms)
        plan = dict(
            argv=[
                sys.executable,
                "-c",
                "import time; time.sleep(.25); print(sum(range(5000000))); time.sleep(.25)",
            ],
            sources=[
                "process",
                dict(id="hardware", optional=True),
                dict(id="linux.perf", optional=True),
            ],
            linux_events=[native],
            linux_sample=dict(event=raw, period=1000000),
            interval_ms=30,
        )
        review = self.run_op("preview", plan=plan)
        counter = review["sources"][1]["events"][0]
        sampler = review["sources"][2]["sampling"]["event"]
        self.assertEqual(counter["native"]["alias"], text)
        self.assertEqual(sampler["native"]["terms"], terms)
        for key in ("event_type", "selector", "config1", "config2", "config3"):
            self.assertEqual(counter.get(key), sampler.get(key), key)
        rid = self.run_op("record", request="alias", plan=plan, preview=review)["id"]
        summary = self.wait(rid)["summary"]
        self.assertEqual(int(summary["execution"]["stdout"]), sum(range(5000000)))
        rows = self.run_op("query", id=rid, source="hardware", limit=1000)["rows"]
        self.assertTrue(rows, summary["sources"])
        for row in rows:
            self.assertEqual(row["definition"], counter)
            if row["kind"] == "metric":
                self.assertEqual(row["name"], name)
                self.assertGreater(row["running_ns"], 0)
            else:
                self.assertTrue(row["reason"])
                self.assertNotIn("value", row)
        page = self.run_op("query", id=rid, source="linux.perf", limit=128)
        samples = page["rows"]
        while page.get("cursor"):
            page = self.run_op(
                "query", id=rid, source="linux.perf", cursor=page["cursor"], limit=1000
            )
            samples.extend(page["rows"])
        self.assertEqual(len(samples), summary["sources"][2]["observations"])
        self.assertTrue(samples or summary["sources"][2]["reason"])
        for row in samples:
            self.assertEqual(row["definition"], sampler)
            if row["kind"] == "sample":
                self.assertEqual(row["name"], "verified_raw")
                self.assertEqual(row["requested_period_events"], 1000000)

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
