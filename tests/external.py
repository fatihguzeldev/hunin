"""A persistent target belongs to the caller, including on stop or timeout."""

import os
import sys
import time
import unittest

from workspace import Client


class External(Client):
    def test_targets_and_comparison_fields_require_matching_boundaries(self):
        launch = dict(argv=[sys.executable, "-c", "pass"], sources=[])
        interval = dict(field="external.interval_ns")
        cases = [dict(name=name, plan=launch) for name in ("a", "b")]
        method = dict(cases=cases, comparison=dict(a="a", b="b", method=interval))
        self.run_op("schedule", method=method, reject=True)
        persistent = dict(pid=os.getpid())
        self.run_op(
            "schedule",
            method=dict(cases=[dict(name="a", plan=dict(persistent, duration_ms=120))]),
            reject=True,
        )
        boundary = dict(boundary="request", timeout_ms=500)
        cases[0].update(plan=persistent, external=boundary)
        self.run_op("schedule", method=method, reject=True)
        cases[1].update(plan=persistent, external=boundary)
        self.assertEqual(self.run_op("schedule", method=method)["max_launches"], 0)
        interval["independent"] = True
        self.run_op("schedule", method=method, reject=True)
        method["comparison"]["method"] = dict(field="duration_ns")
        self.run_op("schedule", method=method, reject=True)

    def launch(self, timeout=5000, repetitions=2):
        case = dict(
            name="live",
            plan=dict(pid=os.getpid(), interval_ms=120),
            external=dict(boundary="one request", timeout_ms=timeout),
        )
        method = dict(
            cases=[case],
            repetitions=repetitions,
            max_launches=0,
            checks=[{"field": "external.report.checksum", "equals": 1777}],
        )
        preview = self.run_op("schedule", method=method)
        self.assertEqual(preview["max_launches"], 0)
        self.owner = self.run_op(
            "experiment", request="start", method=method, preview=preview
        )["id"]

    def awaiting(self, previous=None):
        end = time.monotonic() + 5
        while time.monotonic() < end:
            item = self.run_op("get", id=self.owner)
            signal = item.get("external", {})
            if signal.get("state") == "waiting" and signal["recording"] != previous:
                return signal["recording"]
            time.sleep(0.025)
        self.fail(str(item)[:800])

    def signal(self, trial, boundary, name, **opts):
        return self.run_op(
            "signal",
            request=name,
            trial=trial,
            boundary=boundary,
            id=self.owner,
            **opts,
        )

    def test_two_operations_on_one_process(self):
        self.launch()
        prior = None
        for n in range(2):
            current = self.awaiting(prior)
            self.signal(current, "finish", f"early{n}", reject=True)
            if prior:
                self.signal(prior, "begin", "stale", reject=True)
            receipt = self.signal(current, "begin", f"begin{n}")
            self.assertEqual(self.signal(current, "begin", f"begin{n}"), receipt)
            self.signal(current, "begin", f"again{n}", reject=True)
            checksum = sum(range(60)) + 7
            self.signal(
                current,
                "finish",
                f"end{n}",
                report=dict(completed_work=1, checksum=checksum, outcome=True),
            )
            prior = current
        item = self.wait(self.owner)
        self.assertEqual(item["status"], "complete")
        outcomes = [t["actual"] for t in item["history"]]
        self.assertEqual(len(outcomes), 2)
        self.assertEqual(outcomes[0]["target"], outcomes[1]["target"])
        self.assertNotEqual(outcomes[0]["recording"], outcomes[1]["recording"])
        self.assertTrue(
            all(r["external"]["interval_ns"] > 0 and not r["exited"] for r in outcomes)
        )

        comparison = self.run_op(
            "compare_saved",
            a=[dict(experiment=self.owner, case="live", position=0)],
            b=[dict(experiment=self.owner, case="live", position=1)],
            method=dict(field="external.interval_ns", independent=True),
        )
        self.assertEqual(comparison["shared_targets"], [outcomes[0]["target"]])
        self.assertTrue(comparison["descriptive_only"])
        self.assertEqual(comparison["decision"], "inconclusive")
        self.assertTrue(comparison["comparable"])

    def test_expiration_does_not_manufacture_completion(self):
        self.launch(400)
        current = self.awaiting()
        item = self.wait(self.owner)
        self.assertEqual(item["status"], "stopped")
        self.assertEqual(item["external"]["state"], "expired")
        self.signal(current, "begin", "expired", reject=True)
        self.assertEqual(item["positions"][1]["status"], "unstarted")

    def test_bad_report_blocks_next_boundary(self):
        self.launch()
        current = self.awaiting()
        self.signal(current, "begin", "one")
        self.signal(
            current, "finish", "no-count", report=dict(outcome=True), reject=True
        )
        self.signal(
            current,
            "finish",
            "two",
            report=dict(outcome=True, completed_work=1, checksum=0),
        )
        item = self.wait(self.owner)
        self.assertEqual(item["status"], "partial")
        self.assertFalse(item["history"][0]["passed"])
        self.assertEqual(item["positions"][1]["status"], "unstarted")


if __name__ == "__main__":
    unittest.main()
