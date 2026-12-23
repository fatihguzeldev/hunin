"""Do not let mixed host evidence silently become a support claim."""

import json
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

import browser_matrix
import matrix
from report import collect


class Report(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def control(self, name, **outcome):
        path = self.root / name
        data = {
            "binary": "build",
            "host": "Linux",
            "arch": "aarch64",
            "os": "test",
            "uid": 1000,
            "results": [
                {
                    "host": "Linux",
                    "runtime": "python",
                    "mode": "attach",
                    "variants": {"default": outcome},
                }
            ],
        }
        path.write_text(json.dumps(data))
        return path

    def test_reject_wrong_interpreter(self):
        path = self.control("bad", smoke=True, configuration={"implementation": "PyPy"})
        with self.assertRaisesRegex(ValueError, "interpreter"):
            collect([(path, None)])

    def test_malformed_verdict_cannot_count_as_a_pass(self):
        for result in [dict(smoke="false"), dict(smoke=1), dict(support="passed")]:
            with self.assertRaisesRegex(ValueError, "smoke"):
                collect([(self.control("bad", **result), None)])

    def test_a_later_smoke_does_not_erase_failed_verification(self):
        failed = self.control("error", support="failed verification", smoke=False)
        new = self.control("current", smoke=True, configuration={"implementation": "CPython"})
        report = collect([(failed, None), (new, None)])
        linux = report["latest_primary_by_host"]["Linux"]
        self.assertEqual(linux["smoke_passed"], 1)
        self.assertEqual(linux["earlier_failed_attempts"], 1)
        self.assertEqual(linux["by_build"], {"build": {"passed": 1}})
        self.assertEqual(linux["assessments"]["unknown"], 1)
        self.assertEqual(report["results"][1]["variants"]["default"]["latest_primary_source"], 1)

    @unittest.skipIf(os.name == "nt", "cost controls require resource")
    def test_rolling_readback_binds_a_value_to_its_target_and_read_window(self):
        import cost

        readings = [
            dict(
                name=name,
                unit=unit,
                value=0,
                time_ns=8,
                time_bounds=[7, 8],
                source="process",
                target="root",
                scope="process",
            )
            for name, unit in [("cpu_time", "ns"), ("resident_memory", "bytes")]
        ]
        attempt = {"monitor": [dict(process_readings=readings)] * 3}
        rows = [dict(row, _source="process") for row in readings]
        cost.check_monitor(attempt, rows)
        for changed in [dict(target="peer"), dict(time_bounds=[6, 8]), dict(value=1)]:
            with self.assertRaisesRegex(RuntimeError, "disagrees"):
                cost.check_monitor(attempt, [rows[0], dict(rows[1], **changed)])
        with self.assertRaisesRegex(RuntimeError, "disagrees"):
            cost.check_monitor(attempt, [*rows, rows[0]])

    @unittest.skipIf(os.name == "nt", "cost controls require resource")
    def test_cost_report_requires_all_trials_before_reopening(self):
        import cost

        binary = self.root / "bin"
        binary.write_bytes(b"bin")
        attempts = [
            dict(round=i, mode=name, checked=True, folder=f"{i:02}-{name}")
            for i, batch in enumerate((cost.MODES, ["direct", "live", "rolling"]))
            for name in batch
        ]
        report = dict(
            binary_changed=False,
            hunin_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
            modes=cost.MODES,
            rounds=1,
        )
        with patch.dict(os.environ), patch("cost.BIN", binary), patch("cost.cli") as read:
            for rows in ([], attempts[1:], attempts[:-1] + attempts[:1], attempts + attempts[:1]):
                (self.root / "cost.json").write_text(json.dumps(dict(report, results=rows)))
                with self.assertRaisesRegex(RuntimeError, "missing"):
                    cost.verify(self.root)
            self.assertEqual(os.environ["HUNIN_PERMISSIONS"], "read")
            read.assert_not_called()

    @unittest.skipUnless(sys.platform in ("darwin", "linux"), "host process counters required")
    def test_runtime_cost_does_not_advance_after_an_unsettled_worker(self):
        import runtime_cost

        args = ["runtime_cost.py", "--run", "go", "ruby", "--retain", str(self.root / "cost")]
        with (
            patch.object(sys, "argv", args),
            patch.object(runtime_cost, "cli"),
            patch.object(runtime_cost, "file_digest", return_value="build"),
            patch.object(runtime_cost, "build", return_value=({}, {}, 7)),
            patch.object(runtime_cost, "trial", side_effect=TimeoutError("still busy")) as run,
            patch("builtins.print"),
            self.assertRaises(SystemExit) as exit_code,
        ):
            runtime_cost.main()
        self.assertEqual(exit_code.exception.code, 1)
        run.assert_called_once()
        report = json.loads((self.root / "cost/cost.json").read_text())
        self.assertEqual(report["requested"], ["go", "ruby"])
        self.assertEqual(len(report["runs"]), 1)
        self.assertEqual(report["runs"][0]["error"], "still busy")
        with (
            patch.dict(os.environ),
            patch.object(runtime_cost, "file_digest", return_value="build"),
        ):
            with self.assertRaisesRegex(RuntimeError, "runtime schedule"):
                runtime_cost.verify(self.root, report)
            self.assertEqual(os.environ["HUNIN_PERMISSIONS"], "read")

    @unittest.skipUnless(sys.platform in ("darwin", "linux"), "host process counters required")
    def test_browser_cost_stops_and_refuses_an_unsettled_schedule(self):
        import js_cost
        from contextlib import nullcontext

        retained = self.root / "cost"
        with (
            patch.object(sys, "argv", ["js_cost.py", "--retain", str(retained)]),
            patch.object(js_cost, "cli") as read,
            patch.object(js_cost, "file_digest", return_value="build"),
            patch.object(js_cost, "prepare", return_value=({}, {})),
            patch.object(js_cost, "serve", return_value=nullcontext()),
            patch.object(js_cost, "trial", side_effect=TimeoutError("still busy")) as run,
            patch("builtins.print"),
            patch.dict(os.environ),
        ):
            with self.assertRaises(SystemExit) as stopped:
                js_cost.main()
            self.assertEqual(stopped.exception.code, 1)
            run.assert_called_once()
            report = json.loads((retained / "cost.json").read_text())
            self.assertEqual(report["runs"][0]["attempts"][0]["error"], "still busy")
            read.reset_mock()
            with self.assertRaisesRegex(RuntimeError, "schedule"):
                js_cost.verify(retained)
            self.assertEqual(os.environ["HUNIN_PERMISSIONS"], "read")
            read.assert_not_called()

    @unittest.skipUnless(sys.platform in ("darwin", "linux"), "host process counters required")
    def test_cost_witness_keeps_worker_and_child_measurements_separate(self):
        import cost

        with subprocess.Popen([sys.executable, "-c", "input()"], stdin=subprocess.PIPE) as child:
            try:
                with cost.observe_pid(os.getpid(), period_ms=10) as usage:
                    time.sleep(0.15)
            finally:
                child.communicate(b"\n", timeout=5)
        self.assertNotIn("error", usage)
        records = {r["pid"]: r for r in usage["processes"]}
        parent = records[os.getpid()]
        self.assertIsNone(parent["parent"])
        if not parent.get("child_list_unavailable"):
            self.assertEqual(records[child.pid]["parent"], os.getpid())
        self.assertGreater(parent["start"], 0)
        self.assertGreater(parent["samples"], 1)
        peak = "peak_rss_bytes" if sys.platform == "linux" else "peak_footprint_bytes"
        self.assertGreater(parent[peak], 0)
        self.assertGreaterEqual(parent["cpu_ns"], 0)

    def test_bracket_uses_read_intervals_and_entire_clock_uncertainty(self):
        anchor = dict(host_ns=100, session_lower_ns=0, session_upper_ns=5, clock="CLOCK_MONOTONIC")
        samples = [dict(name=metric, time_ns=t+5, read_start_ns=t, sampling_period_ns=100_000_000)
                   for metric in ("cpu_time", "resident_memory") for t in (0, 35)]
        log = [[110, 120, 13, 78], [124, 130, 21, 210], [131, 134, 34, 561]]
        result = matrix.between.confirm(samples, anchor, log)
        self.assertEqual([item["n"] for item in result], [13, 13])
        with self.assertRaisesRegex(ValueError, "no bracket"):
            matrix.between.confirm(samples, dict(anchor, session_upper_ns=15), log)
        with self.assertRaisesRegex(ValueError, "wrong independent answer"):
            matrix.between.confirm(samples, anchor, [[110, 120, 13, 79], *log[1:]])

    def test_reopening_must_verify_recordings_without_issuing_new_requests(self):
        rows = list(matrix.inventory())
        first = rows[0]["variants"]["default"]
        first.update(recording="abc", receipt="changed", smoke=True)
        manifest = dict(host=rows[0]["host"], results=rows, binary=hashlib.sha256(b"bin").hexdigest())
        file = self.root / "matrix.json"
        file.write_text(json.dumps(manifest))
        binary = self.root / "bin"
        binary.write_bytes(b"bin")
        item = {"version": "v", "status": "complete", "summary": {}, "originals": []}
        with (
            patch.dict(os.environ),
            patch("matrix.BIN", binary),
            patch("matrix.cli", side_effect=[{"revision": "v"}, item]) as read,
            self.assertRaisesRegex(ValueError, "receipt changed"),
        ):
            matrix.verify(self.root)
        self.assertEqual([call.args[1] for call in read.call_args_list], ["status", "get"])
        rows[0]["runtime"] = "../another"
        file.write_text(json.dumps(manifest))
        with (
            patch.dict(os.environ),
            patch("matrix.BIN", binary),
            patch("matrix.cli") as read,
            self.assertRaisesRegex(ValueError, "unexpected matrix entry"),
        ):
            matrix.verify(self.root)
        read.assert_not_called()

    def test_reopening_requires_the_comparison_for_each_successful_repeat(self):
        rows = list(matrix.inventory())
        row = next(row for row in rows if row["mode"] == "combined")
        first = row["variants"]["default"]
        first.update(recording="first", receipt="first", smoke=True)
        binary = self.root / "bin"
        binary.write_bytes(b"bin")
        manifest = dict(host=row["host"], results=rows, binary=hashlib.sha256(b"bin").hexdigest())

        def verify():
            (self.root / "matrix.json").write_text(json.dumps(manifest))
            matrix.verify(self.root)

        with (
            patch.dict(os.environ),
            patch("matrix.BIN", binary),
            patch("matrix.cli", return_value={"revision": "v"}),
            patch("matrix.receipt", side_effect=lambda _, handle: handle),
            patch("matrix.compare_reopened", return_value={"difference_ns": 7}) as compare,
            patch("builtins.print"),
        ):
            verify()  # Legacy single run.
            manifest["repeat"] = True
            with self.assertRaisesRegex(ValueError, "missing repeat recording"):
                verify()
            first["repeat"] = dict(recording="second", receipt="second", smoke=True)
            for legacy in (False, True):
                if legacy:
                    del manifest["repeat"]
                with self.assertRaisesRegex(ValueError, "missing comparison"):
                    verify()
                first["comparison"] = {"difference_ns": 7}
                verify()
                compare.assert_called_once()
                self.assertEqual(compare.call_args.kwargs["saved"], first.pop("comparison"))
                compare.reset_mock()

    def test_all_attempts_keep_their_configuration(self):
        blocked = self.control("normal", support="blocked")
        other = self.control("alternative", smoke=True, configuration={"implementation": "CPython"})
        report = collect([(blocked, None), (other, "alternative")])
        self.assertEqual(report["pairs"], 46)
        self.assertEqual(len(report["results"]), 184)
        self.assertEqual(report["primary_variants"], {"blocked": 1, "unexercised": 247})
        self.assertEqual(report["alternative_only_passes"], 1)
        attempt = report["results"][1]["variants"]["default"]
        self.assertEqual(len(attempt["attempts"]), 2)
        self.assertEqual(attempt["support"], "unknown")
        self.assertEqual(attempt["latest_primary_smoke"], "blocked")


@patch("sys.platform", "win32")
class WindowsControls(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_native_build_uses_real_image_and_binds_debug_input(self):
        guide = dict(
            files={"probe.cpp": "int main(){int checksum = 0;}\n"},
            build=["cl.exe", "/Zi", "/Feprobe.exe", "probe.cpp"],
            plan=dict(argv=["./probe.exe"]),
            bundle_sha256="example",
        )
        tool = self.root / "clang-cl.exe"
        image = self.root / "probe.exe"
        image.touch()
        (self.root / "probe.pdb").write_bytes(b"symbols")
        with (
            patch("matrix.cli", return_value=guide),
            patch(
                "matrix.shutil.which",
                side_effect=lambda name: str(tool) if name == "clang-cl.exe" else None,
            ),
            patch("matrix.subprocess.run") as build,
            patch("matrix.tool_version", return_value=["clang"]),
        ):
            plan, configuration = matrix.prepare(self.root, "cpp", "default")
        self.assertEqual(build.call_args.args[0][0], str(tool))
        self.assertEqual(plan["argv"], [str(image.resolve())])
        self.assertIn("probe.pdb", plan["inputs"])
        for name in ["probe.cpp", "probe.pdb"]:
            self.assertEqual(
                configuration["inputs"][name],
                hashlib.sha256((self.root / name).read_bytes()).hexdigest(),
            )

    def test_system_trace_requires_both_explicit_opt_in_and_symbols(self):
        base = dict(inputs=["probe.pdb"], checks=dict(stdout="1777\r\n"))
        with patch("matrix.cli", return_value={"admissible": False, "sources": []}) as cli:
            for runtime in ("c", "cpp", "rust"):
                for mode in ("prepared", "combined"):
                    with patch.dict(os.environ, HUNIN_TEST_ETW="1"):
                        self.assertEqual(
                            matrix.exercise(self.root, runtime, mode, base)["support"], "blocked"
                        )
                        cli.assert_not_called()
                    with patch.dict(os.environ, HUNIN_TEST_ETW="system"):
                        matrix.exercise(self.root, runtime, mode, dict(base, inputs=[]))
                        cli.assert_not_called()
                        matrix.exercise(self.root, runtime, mode, base)
                        plan = cli.call_args.kwargs["plan"]
                        self.assertEqual(plan["etw_scope"], "system")
                        self.assertNotIn("etw_io", plan)
                        self.assertIn("windows.etw", plan["sources"])
                        self.assertEqual("sdk" in plan["sources"], mode == "combined")
                        cli.reset_mock()
            matrix.exercise(self.root, "c", "launch", base)
            self.assertEqual(cli.call_args.kwargs["plan"]["sources"], ["process"])
            self.assertNotIn("etw_scope", cli.call_args.kwargs["plan"])

    def test_etw_rejects_unrelated_or_unresolved_frames(self):
        execution = dict(pid=10, target="windows:10:filetime:20000")
        row = dict(
            **execution, kind="windows.etw.sample", stack=[dict(name="measured", build="matched")]
        )
        with patch("matrix.cli") as cli:

            def check(**fields):
                cli.return_value = dict(rows=[dict(row, **fields)], result=dict(included=1))
                return matrix.profile_evidence(self.root, "test", "windows.etw", execution)

            self.assertEqual(check()["frame"]["build"], "matched")
            self.assertEqual(
                cli.call_args.kwargs["query"],
                dict(where=dict(**execution, kind="windows.etw.sample"), anywhere="measured"),
            )
            self.assertIsNone(check(pid=11))
            self.assertIsNone(check(target="windows:10:filetime:30000"))
            self.assertIsNone(check(kind="windows.etw.report"))
            self.assertIsNone(check(stack=[dict(name="idle", build="matched")]))
            self.assertIsNone(check(stack=[dict(name="measured")]))

    def test_launcher_identity_and_browser_version_without_starting_a_profile(self):
        exe = self.root / "actual.exe"
        exe.touch()
        for runtime, implementation in [
            ("python", "CPython"),
            ("pypy", "PyPy"),
            ("node", "node"),
            ("bun", "bun"),
            ("deno", "deno"),
        ]:
            with patch("matrix.subprocess.check_output") as launch:
                launch.return_value = json.dumps([str(exe), implementation, "1.2.3"])
                path, meta = matrix.interpreter(runtime, "launcher.exe")
                self.assertEqual((path, meta["implementation"]), (str(exe), implementation))
                with self.assertRaisesRegex(RuntimeError, "selected"):
                    matrix.interpreter("node" if runtime != "node" else "bun", "launcher.exe")
        with (
            patch.dict(os.environ, SystemRoot=str(self.root)),
            patch("browser_matrix.subprocess.check_output", return_value=b"140.5\r\n") as version,
        ):
            self.assertEqual(browser_matrix.browser_version(exe, self.root), "140.5")
            self.assertNotIn(str(exe), version.call_args.args[0])
            self.assertEqual(version.call_args.kwargs["env"]["HUNIN_BROWSER_FILE"], str(exe))


if __name__ == "__main__":
    unittest.main()
