"""Compare saved populations and measured work through the project API."""

import json
from pathlib import Path
import sys
import unittest

from workspace import Client


class Experiments(Client):
    def test_continuation_is_specific_to_the_observed_sdk_verdict(self):
        files = self.run_op("sdk", language="python")["files"]
        (self.root / "hunin.py").write_text(files["hunin.py"])
        script = self.root / "checks.py"
        script.write_text("""import sys
from hunin import observe
with open("entries", "a") as f: print(sys.argv[1], file=f)
observe("mark", "entered")
for _ in range(int(sys.argv[2])): observe("check", "valid", True)
""")
        log = self.root / "entries"
        for count, verdict in [(2, "conflicting"), (0, "unavailable")]:
            for allowed in ("failed", verdict):
                cases = []
                for name, reports in [("A", count), ("B", 1)]:
                    plan = dict(
                        mode="prepared",
                        argv=[sys.executable, str(script), name, str(reports)],
                        cwd=str(self.root),
                        inputs=["hunin.py"],
                        sources=["sdk"],
                        checks={"sdk": {"valid": True}},
                        sdk_check_scope={"valid": "one"},
                    )
                    cases.append(dict(name=name, plan=plan, warmups=int(name == "B")))
                method = dict(cases=cases, continue_on=[allowed])
                preview = self.run_op("schedule", method=method)
                job = self.run_op(
                    "experiment", request=f"scope-{count}-{allowed}", method=method, preview=preview
                )
                item = self.run_op(
                    "wait", id=job["id"], timeout_ms=10000, expected_exit=int(allowed == verdict)
                )
                self.assertEqual(item["status"], "failed" if allowed == verdict else "partial")
                expected = ["A", "B", "B"] if allowed == verdict else ["A"]
                self.assertEqual(log.read_text().splitlines(), expected, (allowed, verdict))
                first = item["summary"]["history"][0]
                self.assertEqual(first["blockers"], [verdict])
                self.assertFalse(first["passed"])
                log.unlink()

    def measured(self, field, second="ok", first="ok", repetitions=1, **bounds):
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
if variant in ("rate-a", "rate-b"):
    # Fixed reports exercise the exact arithmetic boundary independently of host speed.
    data.update(completed_work=5 if variant == "rate-a" else 2, elapsed_ns=3_000_000)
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
        method = dict(
            cases=cases, repetitions=repetitions, comparison=dict(a="A", b="B", method=comparison)
        )
        preview = self.run_op("schedule", method=method)
        self.assertFalse((self.root / "attempts").exists())
        exp = self.run_op("experiment", request="measure", method=method, preview=preview)
        self.run_op("wait", id=exp["id"], timeout_ms=10000, reject=second not in ("ok", "rate-b"))
        args = dict(
            a=[dict(experiment=exp["id"], case="A")],
            b=[dict(experiment=exp["id"], case="B")],
            method=comparison,
        )
        result = self.run_op("compare_saved", **args)
        self.assertFalse(result["retrospective"])
        return result

    def test_paired_duration_is_a_measurement_and_not_a_trial_status(self):
        def member(label, end):
            base = dict(operation="work-1", name="request", clock="wall")
            rows = [dict(base, kind="start", time_ns=10)]
            if end is not None:
                rows.append(dict(base, kind="end", time_ns=end))
            item = self.run_op("contribute", request=label, source="api", rows=rows)
            frozen = self.run_op(
                "save",
                request="save-" + label,
                title=label,
                id=item["id"],
                revision=item["revision"],
                query={"op": "operations"},
            )
            return [{"selection": frozen["id"]}]

        a = member("first", 70)
        method = {"field": "duration"}
        good = self.run_op("compare_saved", a=a, b=member("second", 95), method=method)
        self.assertEqual(good["difference"], 25, good)
        self.assertTrue(good["descriptive_only"])
        self.assertEqual(good["a"]["included"][0]["operation_status"], "paired")
        bad = self.run_op("compare_saved", a=a, b=member("unmatched", None), method=method)
        self.assertIsNone(bad["difference"])
        self.assertEqual(bad["b"]["counts"]["excluded"], 1)

    def test_fixed_time_uses_observed_time_and_completed_units(self):
        result = self.measured("workload.units_per_second", budget_ns=2_000_000)
        log = [json.loads(s) for s in (self.root / "attempts").read_text().splitlines()]
        self.assertEqual(len(log), 2)
        rates = [e["completed_work"] * 1e9 / e["elapsed_ns"] for e in log]
        self.assertEqual(result["unit"], "units/s")
        self.assertAlmostEqual(result["difference"], rates[1] - rates[0], msg=result)
        self.assertTrue(result["a"]["included"][0]["workload"]["row"])
        self.assertTrue(result["descriptive_only"])

    def test_exact_rate_at_the_paired_tolerance_is_eligible(self):
        result = self.measured(
            "workload.units_per_second",
            first="rate-a",
            second="rate-b",
            repetitions=6,
            budget_ns=2_000_000,
            pair_by="pair",
            direction="higher",
            controls=["mode"],
            independent=True,
            confidence=0.95,
            tolerance=1000,
        )
        differences = result["paired"]["differences"]
        self.assertEqual(differences["interval"]["bounds"], [-1000, -1000])
        self.assertEqual(differences["threshold"]["within"], 6)
        self.assertEqual(result["decision"], "within tolerance", result["conditions"])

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

    def test_saved_elapsed_projections_retain_completed_work(self):
        def save(label, work, value, op):
            record = self.run_op(
                "contribute",
                request=label,
                source="metrics",
                rows=[{"value": value, "unit": "ms", **work}],
            )
            saved = self.run_op(
                "save",
                request=f"save-{label}",
                title=label,
                id=record["id"],
                revision=record["revision"],
                query=dict(op=op),
            )
            return [{"selection": saved["id"]}]

        for op in ["value", "distribution"]:
            method = dict(field="median") if op == "distribution" else {}
            a = save(op + "-a", {"completed_work": 8}, 100, op)
            b = save(op + "-b", {"controls": {"completed_work": 4}}, 50, op)
            c = save(op + "-c", {"controls": {"completed_work": 8}}, 80, op)
            wrong = self.run_op("compare_saved", a=a, b=b, method=method)
            self.assertIn("completed_work", wrong["incompatible"])
            self.assertIsNone(wrong["difference"])
            self.assertIsNone(wrong["ratio"])
            right = self.run_op("compare_saved", a=a, b=c, method=method)
            self.assertEqual(right["difference"], -20)

    def test_counter_projection_compares_definitions_and_retains_observed_wraps(self):
        def saved(name, wraps, modulus=256):
            readings = [
                dict(time_ns=0, value=100, all=20, unit="cycles", units={"all": "bytes"}),
                dict(time_ns=5, value=110, all=22, unit="cycles", units={"all": "bytes"}),
            ]
            record = self.run_op("contribute", request=name, source="metrics", rows=readings)
            selection = self.run_op(
                "save",
                request=f"save-{name}",
                id=record["id"],
                title=name,
                revision=record["revision"],
                query=dict(
                    op="ratio",
                    denominator="all",
                    counter=dict(continuous=True, modulus=modulus, wraps=wraps),
                    denominator_counter=dict(continuous=True, extended=True),
                ),
            )
            return [{"selection": selection["id"]}]

        a = saved("A", 0)
        b = saved("B", 1)
        same = self.run_op("compare_saved", a=a, b=b, method={})
        self.assertEqual(same["unit"], "cycles/bytes")
        self.assertEqual(same["difference"], 128)
        c = saved("C", 1, 512)
        mismatch = self.run_op("compare_saved", a=a, b=c, method={})
        self.assertIn("_projection", mismatch["incompatible"])
        self.assertIsNone(mismatch["difference"])

    def test_counter_ratio_keeps_intermediate_inputs_when_comparing_saved_answers(self):
        readings = [
            dict(time_ns=t, value=100 + t, all=20 + 2 * t, unit="cycles", units={"all": "bytes"})
            for t in range(4)
        ]
        record = self.run_op("contribute", request="readings", source="metrics", rows=readings)

        def saved(name, times):
            counter = dict(continuous=True, extended=True)
            selection = self.run_op(
                "save",
                request=name,
                id=record["id"],
                title=name,
                revision=record["revision"],
                query=dict(
                    op="ratio",
                    denominator="all",
                    counter=counter,
                    denominator_counter=counter,
                    where={"time_ns": times},
                ),
            )
            row = self.run_op("get", id=selection["id"])["result"]["rows"][0]
            return [{"selection": selection["id"]}], row

        a, outer = saved("outer", [0, 3])
        b, inner = saved("inner", [1, 2])
        self.assertEqual(outer["value"], 0.5)
        self.assertEqual(len(outer["refs"]), 2)
        for leg in ["numerator_change", "denominator_change"]:
            self.assertEqual(outer[leg]["continuity_refs"], inner["refs"])
        error = self.run_op("compare_saved", a=a, b=b, method={}, reject=True)
        self.assertIn("observation reused", error)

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
