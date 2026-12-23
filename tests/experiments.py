"""Compare saved populations and measured work through the project API."""

import json
from pathlib import Path
import sys
import unittest

from workspace import Client


class Experiments(Client):
    def measured(self, field, second="ok", first="ok", **bounds):
        sdk = Path(__file__).resolve().parents[1] / "sdk" / "python" / "hunin.py"
        (self.root / "hunin.py").write_bytes(sdk.read_bytes())
        script = self.root / "run.py"
        script.write_text(
            """import json, sys, time
from hunin import observe

mode, variant = sys.argv[1:]
budget = 2_000_000
iterations = 200 if variant != "less" else 100
started = time.perf_counter_ns()
n = 0
while (n < iterations if mode == "workload.elapsed_ns" else time.perf_counter_ns()-started < budget):
    checksum = sum(range(60)) + 7
    n += 1
data = dict(completed_work=n, elapsed_ns=time.perf_counter_ns()-started)
if mode == "workload.units_per_second":
    data["budget_ns"] = budget
with open("attempts", "a") as f:
    print(json.dumps(data), file=f)
if variant == "checksum":
    data = {"checksum": checksum, "elapsed_ns": data["elapsed_ns"], "budget_ns": budget}
observe("custom", "workload", dict(data, passed=True, units_per_second=123))
if variant == "duplicate":
    observe("custom", "workload", data)
sys.stdout.buffer.write(b"1777\\n" if checksum == 1777 and variant != "wrong" else b"0\\n")
"""
        )
        cases = []
        for name, variant in [("A", first), ("B", second)]:
            plan = dict(
                mode="prepared",
                argv=[sys.executable, str(script), field, variant],
                cwd=str(self.root),
                sources=["sdk"],
                inputs=["hunin.py"],
                checks={"stdout": "1777\n"},
            )
            cases.append(dict(name=name, plan=plan))
        comparison = dict(field=field, required_checks=["stdout"], vary=["argv"], **bounds)
        method = dict(cases=cases, comparison=dict(a="A", b="B", method=comparison))
        preview = self.run_op("schedule", method=method)
        self.assertFalse((self.root / "attempts").exists())
        exp = self.run_op("experiment", request="measure", method=method, preview=preview)
        self.run_op("wait", id=exp["id"], timeout_ms=10000, reject=second != "ok")
        args = dict(
            a=[dict(experiment=exp["id"], case="A")],
            b=[dict(experiment=exp["id"], case="B")],
            method=comparison,
        )
        result = self.run_op("compare_saved", **args)
        self.assertFalse(result["retrospective"])
        return result

    def test_fixed_time_uses_observed_time_and_completed_units(self):
        result = self.measured("workload.units_per_second", budget_ns=2_000_000)
        log = [json.loads(s) for s in (self.root / "attempts").read_text().splitlines()]
        self.assertEqual(len(log), 2)
        rates = [e["completed_work"] * 1e9 / e["elapsed_ns"] for e in log]
        self.assertEqual(result["unit"], "units/s")
        self.assertAlmostEqual(result["difference"], rates[1] - rates[0], msg=result)
        self.assertTrue(result["a"]["included"][0]["workload"]["row"])
        self.assertTrue(result["descriptive_only"])

    def test_fixed_work(self):
        result = self.measured("workload.elapsed_ns", completed_work=200)
        log = [json.loads(s) for s in (self.root / "attempts").read_text().splitlines()]
        self.assertEqual(result["difference"], log[1]["elapsed_ns"] - log[0]["elapsed_ns"])

    def test_changed_amount_is_not_a_speedup(self):
        result = self.measured("workload.elapsed_ns", "less", completed_work=200)
        self.assertIsNone(result["difference"])
        self.assertIn("completed_work", result["b"]["excluded"][0]["row"]["reason"])

    def test_output_failure_blocks_a_reported_rate(self):
        result = self.measured("workload.units_per_second", "wrong", budget_ns=2_000_000)
        self.assertIsNone(result["difference"])
        self.assertFalse(result["checks_passed"])

    def test_checksum_cannot_supply_the_count(self):
        result = self.measured("workload.units_per_second", "checksum", budget_ns=2_000_000)
        self.assertIsNone(result["difference"])
        self.assertIn("completed_work", result["b"]["excluded"][0]["row"]["reason"])

    def test_ambiguous_measurement_blocks_the_next_trial(self):
        result = self.measured("workload.elapsed_ns", first="duplicate", completed_work=200)
        self.assertEqual(len((self.root / "attempts").read_text().splitlines()), 1)
        self.assertEqual(result["b"]["counts"]["unstarted"], 1)
        self.assertIn("exactly one", result["a"]["excluded"][0]["row"]["reason"])

    def test_saved_rates_compare_the_denominator_definition_not_its_total(self):
        def selection(name, count, elapsed, denominator):
            row = {
                "completed": count,
                denominator: elapsed,
                "units": {"completed": "units", denominator: "s"},
            }
            record = self.run_op("contribute", request=name, source="metrics", rows=[row])
            saved = self.run_op(
                "save",
                request=f"save-{name}",
                title=name,
                id=record["id"],
                revision=record["revision"],
                query=dict(op="ratio", field="completed", denominator=denominator),
            )
            return [{"selection": saved["id"]}]

        a = selection("A", 8, 2, "elapsed")
        b = selection("B", 15, 3, "elapsed")
        result = self.run_op("compare_saved", a=a, b=b, method={})
        self.assertEqual(result["difference"], 1, result)
        self.assertEqual(result["unit"], "units/s")
        self.assertEqual(result["ratio"], 1.25)
        c = selection("C", 10, 2, "cpu_time")
        other = self.run_op("compare_saved", a=a, b=c, method={})
        self.assertFalse(other["comparable"])
        self.assertIsNone(other["difference"])


if __name__ == "__main__":
    unittest.main()
