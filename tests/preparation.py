"""Trial effects and output boundaries checked against a separate launch log."""

import sys
import unittest

from workspace import Client


class Preparation(Client):
    def setUp(self):
        super().setUp()
        self.marker = self.root / "calls"
        self.script = self.root / "work.py"
        self.script.write_text(
            """import pathlib, sys, time
label=sys.argv[1]
calls=pathlib.Path("calls")
with calls.open("a") as f: print(label,file=f)
if label=="wait": time.sleep(.3)
if label=="probe": print("yes" if calls.read_text().count("probe")>1 else "no")
if label=="bad": sys.exit(1)
"""
        )

    def plan(self, label):
        return dict(
            argv=[sys.executable, str(self.script), label],
            cwd=str(self.root),
            sources=[],
            checks={"exit_code": 0},
        )

    def method(self):
        return dict(
            cases=[
                dict(
                    name="a",
                    plan=self.plan("trial"),
                    preparation=dict(
                        scope="case",
                        reset=self.plan("reset"),
                        timeout_ms=4000,
                        ready=dict(self.plan("probe"), checks={"stdout": "yes\n"}),
                        max_probes=3,
                    ),
                )
            ],
            repetitions=2,
        )

    def test_reset_readiness_then_checked_work(self):
        method = self.method()
        self.run_op("schedule", method=dict(method, max_launches=5), reject=True)
        review = self.run_op("schedule", method=method)
        self.assertEqual(review["max_launches"], 6)
        self.assertEqual(review["trials"][1]["prepared_by"], 0)
        self.assertFalse(self.marker.exists())
        e = self.run_op("experiment", request="planned", method=method, preview=review)
        result = self.wait(e["id"])
        self.assertEqual(
            self.marker.read_text().splitlines(), ["reset", "probe", "probe", "trial", "trial"]
        )
        self.assertEqual(len(result["history"]), 2)
        self.assertEqual([r["status"] for r in result["positions"]], ["completed", "completed"])
        attempts = [
            self.run_op("get", id=i, expected_exit=int(j == 1))
            for j, i in enumerate(result["positions"][0]["recordings"])
        ]
        self.assertEqual([r["phase"] for r in attempts], ["reset", "ready", "ready", "measure"])
        self.assertEqual(attempts[1]["status"], "failed")

    def test_failed_reset_stops_before_any_work(self):
        method = self.method()
        method["cases"][0]["preparation"]["reset"] = self.plan("bad")
        e = self.run_op("experiment", request="start", method=method)
        result = self.run_op("wait", id=e["id"], timeout_ms=5000, expected_exit=1)
        self.assertEqual(self.marker.read_text(), "bad\n")
        self.assertEqual(
            [r["status"] for r in result["positions"]], ["preparation_failed", "unstarted"]
        )
        self.assertEqual(result["history"][0]["actual"]["phase"], "reset")

    def test_probe_ceiling_and_timeout(self):
        for request in ("limit", "timeout"):
            method = self.method()
            phase = method["cases"][0]["preparation"]
            if request == "limit":
                phase["max_probes"] = 1
            else:
                phase.update(timeout_ms=125, reset=self.plan("wait"))
            e = self.run_op("experiment", request=request, method=method)
            result = self.run_op(
                "wait", id=e["id"], timeout_ms=5000, expected_exit=int(request == "limit")
            )
            self.assertFalse(result["history"][0]["passed"])
            self.assertNotIn("trial", self.marker.read_text())
            self.assertEqual(result["positions"][1]["status"], "unstarted")

    def test_unknown_control_and_probe_binding_fail_before_reset(self):
        method = self.method()
        self.run_op("schedule", method=dict(method, unknown=True), reject=True)
        phase = method["cases"][0]["preparation"]
        phase["ready"] = self.plan("probe")
        self.run_op("experiment", method=method, request="no", reject=True)
        phase["ready"].update(mode="prepared", sources=["sdk"], checks={"sdk": {}})
        self.run_op("schedule", method=method, reject=True)
        phase["ready"]["checks"]["sdk"]["status"] = "ready"
        self.run_op("schedule", method=method)
        self.assertFalse(self.marker.exists())


if __name__ == "__main__":
    unittest.main()
