"""Admission decisions must match the commands observed outside Hunin."""

import concurrent.futures
from contextlib import closing
from itertools import combinations
import os
import shlex
import shutil
import sqlite3
import sys
import time
import unittest

from workspace import Client


class Discovery(Client):
    def test_select_process_with_lifetime_and_reject_a_stale_instance(self):
        before = self.run_op("status")["revision"]
        pid = os.getpid()
        selection = self.run_op("discover", pid=pid)
        target = selection["targets"]
        self.assertEqual([p["pid"] for p in target["processes"]], [pid])
        self.assertEqual(target["attach"]["lifetime"], target["processes"][0]["lifetime"])
        self.assertTrue(target["modules"]["entries"], target["modules"])
        self.assertTrue(all("attach" in s["modes"] for s in selection["sources"]))
        self.assertIn("python.calls", [s["id"] for s in selection["alternatives"]])
        plan = dict(target["attach"], sources=["process"], duration_ms=200, interval_ms=20)
        approved = self.run_op("preview", plan=plan)
        self.assertEqual(approved["binding"]["target"], target["processes"][0])
        self.run_op("discover", pid=pid, lifetime="stale", reject=True)
        self.run_op("discover", pid=pid, mode="prepared", reject=True)
        self.run_op("discover", lifetime=plan["lifetime"], reject=True)
        self.run_op("preview", plan=plan | dict(lifetime="stale"), reject=True)
        self.assertEqual(self.run_op("status")["revision"], before)
        rid = self.run_op("record", plan=plan, preview=approved, request="selected")["id"]
        self.assertEqual(self.wait(rid)["summary"]["execution"]["target"], target["target"])
        rows = self.run_op("query", id=rid, source="process")["rows"]
        self.assertEqual({r["target"] for r in rows}, {target["target"]})

    def test_managed_settings_are_defaults_not_an_exhaustive_list(self):
        inventory = self.run_op("discover", mode="prepared")
        sources = {item["id"]: item for item in inventory["sources"]}
        jfr = sources["hotspot.jfr"]["defaults"]
        self.assertIn("jdk.ExecutionSample", jfr["jfr_events"])
        self.assertIn("jdk.DataLoss", jfr["jfr_events"])
        self.assertIn("export filter", jfr["selection"])
        clr = sources["coreclr.eventpipe"]["defaults"]
        self.assertEqual(clr["eventpipe_providers"][1]["name"], "Microsoft-Windows-DotNETRuntime")
        self.assertEqual(clr["eventpipe_providers"][1]["level"], 4)

    def test_select_by_observation_runtime_mode_and_recheck_at_preview(self):
        before = self.run_op("status")["revision"]
        goal = dict(observation="calls", runtime="python")
        attach = self.run_op("discover", mode="attach", **goal)
        self.assertIn("build", attach["host"]["system"])
        self.assertEqual(attach["sources"], [])
        blocked = next(s for s in attach["alternatives"] if s["id"] == "python.calls")
        self.assertIn("mode", blocked["reason"])
        prepared = self.run_op("discover", mode="prepared", **goal)
        choices = {s["id"]: s for s in prepared["sources"]}
        self.assertIn("function", choices["python.calls"]["plan_fields"])
        self.assertNotIn("php.calls", choices)
        self.assertFalse(choices["python.calls"]["rolling"])
        native = self.run_op("discover", runtime="pypy", observation="memory")
        self.assertIn("process", [s["id"] for s in native["sources"]])
        self.assertNotIn("python.memory", [s["id"] for s in native["sources"]])
        self.run_op("discover", runtime="unknown", reject=True)
        self.run_op("discover", mode="auto", reject=True)
        self.assertEqual(before, self.run_op("status")["revision"])
        work = self.root / "never.py"
        work.write_text("open('unwanted', 'w').close()")
        review = self.run_op(
            "preview",
            plan={
                "argv": [sys.executable, str(work)],
                "cwd": str(self.root),
                "sources": ["python.calls"],
                "mode": "prepared",
            },
        )
        self.assertFalse(review["admissible"])
        self.assertEqual(review["binding"]["host_system"], attach["host"]["system"])
        self.assertFalse((self.root / "unwanted").exists())


@unittest.skipIf(os.name == "nt", "posix shell control")
class Admission(Client):
    def test_rolling_omits_only_explicitly_optional_exit_profile(self):
        script = self.root / "work.py"
        script.write_text(
            "import time\n"
            "with open('starts', 'a') as f: f.write('x')\n"
            "time.sleep(0.2)\n"
        )
        plan = dict(
            cwd=str(self.root), argv=[sys.executable, str(script)], mode="prepared",
            sources=["process", "python.cprofile"], rolling={},
        )
        blocked = self.run_op("preview", plan=plan)
        self.assertFalse(blocked["admissible"])
        self.assertIn("rolling", blocked["sources"][1]["reason"])
        self.run_op("record", plan=plan, request="blocked", reject=True)
        self.assertFalse((self.root / "starts").exists())
        plan["sources"][1] = dict(id="python.cprofile", optional=True)
        review = self.run_op("preview", plan=plan)
        self.assertTrue(review["admissible"])
        self.assertFalse(review["sources"][1]["available"])
        self.assertEqual(blocked["sources"][0], review["sources"][0])
        rid = self.run_op("record", plan=plan, preview=review, request="allowed")["id"]
        recorded = self.wait(rid)
        self.assertEqual((self.root / "starts").read_text(), "x")
        self.assertEqual(recorded["summary"]["sources"][1]["status"], "unavailable")
        self.assertFalse(recorded["originals"])

    def test_omitted_profiler_preserves_request_without_scheduling_replay(self):
        plan = dict(
            argv=["/bin/sh", "-c", 'test -z "$HUNIN_GPU_PASSES" && sleep .1 && echo once'],
            mode="prepared", max_instrumentation=0,
            sources=["process", dict(id="metal.compute", optional=True)],
            gpu=dict(allow_replay=True, max_passes=2, passes=[["timestamp"]] * 2),
            checks=dict(exit_code=0, stdout="once\n"),
        )
        review = self.run_op("preview", plan=plan)
        self.assertTrue(review["admissible"])
        self.assertEqual(review["sources"][1]["gpu"]["passes"], 2)
        self.assertEqual(review["effects"]["passes"], 1)
        self.assertIsNone(review["effects"]["gpu"])
        self.assertFalse(review["sources"][1]["available"])
        report = self.wait(self.run_op("record", plan=plan, request="single", preview=review)["id"])
        self.assertEqual(report["status"], "complete", report)

    @unittest.skipUnless(shutil.which("node"), "Node runtime required")
    def test_launch_instrumentation_limit_keeps_required_pairs_and_never_replays(self):
        # A wrapper observes dispatch, and the workload observes entry after preloads.
        wrapper = self.root / "node"
        wrapper.write_text(
            '#!/bin/sh\necho "$$" >> launches\nprintf "%s\\n" "$@" >> arguments\n'
            f'exec {shlex.quote(shutil.which("node"))} "$@"\n'
        )
        wrapper.chmod(0o700)
        work = self.root / "work.cjs"
        work.write_text(
            "require('node:fs').appendFileSync('entries',process.pid+'\\n');"
            "setImmediate(() => {const end=performance.now()+100;"
            "while(performance.now()<end) {} });"
        )
        helpers = {"node.cpu": "profile.cjs", "node.memory": "node_memory.cjs",
                   "node.tasks": "tasks.cjs"}
        plan = dict(
            mode="prepared", cwd=str(self.root), argv=[str(wrapper), str(work)],
            max_instrumentation=2, sources=["process", *helpers],
        )
        discovered = self.run_op("discover", mode="prepared")["sources"]
        for offer in discovered:
            if offer["id"] in helpers or offer["id"] == "process":
                self.assertEqual(offer["launch_instrumentation"], offer["id"] in helpers)
        blocked = self.run_op("preview", plan=plan)
        self.assertFalse(blocked["admissible"])
        self.assertTrue(blocked["sources"][0]["available"])
        pairs = {frozenset(pair) for pair in combinations(helpers, 2)}
        for source in blocked["sources"][1:]:
            conflict = source["conflict"]
            self.assertEqual(conflict["capacity"], 2)
            self.assertEqual(conflict["requested"], list(helpers))
            self.assertFalse(conflict["automatic_replay"])
            self.assertEqual({frozenset(p) for p in conflict["one_pass_subsets"]}, pairs)
            self.assertIn("same workload execution", conflict["effects"])
        self.run_op("record", plan=plan, request="triple", preview=blocked, reject=True)
        self.assertEqual(self.run_op("preview", plan=plan), blocked)
        self.assertFalse((self.root / "launches").exists())
        self.assertFalse((self.root / "entries").exists())
        self.assertTrue(self.run_op("preview", plan=dict(plan, max_instrumentation=3))["admissible"])
        zero = self.run_op("preview", plan=dict(plan, max_instrumentation=0))
        self.assertTrue(zero["sources"][0]["available"])
        self.assertFalse(zero["admissible"])
        self.assertEqual(zero["sources"][1]["conflict"]["separate_passes"], [])
        for bad in [-1, True, 0.4, None]:
            self.run_op("preview", plan=dict(plan, max_instrumentation=bad), reject=True)

        for i, pair in enumerate([*combinations(helpers, 2), ("node.cpu", "node.tasks")]):
            selected = ["process", *pair]
            if i == 3:
                selected.insert(0, dict(id="node.memory", optional=True))
            case = dict(plan, sources=selected)
            review = self.run_op("preview", plan=case)
            self.assertTrue(review["admissible"], review["sources"])
            self.assertEqual(review["effects"]["launches"], 1)
            rid = self.run_op("record", request=f"pair-{i}", preview=review, plan=case)["id"]
            report = self.wait(rid)
            self.assertEqual(report["status"], "complete", report)
            results = {r["id"]: r for r in report["summary"]["sources"]}
            for source in pair:
                self.assertEqual(results[source]["status"], "complete", results[source])
                self.assertGreater(results[source]["observations"], 0)
            if i == 3:
                self.assertEqual(results["node.memory"]["status"], "unavailable")
                self.assertIn("max_instrumentation", results["node.memory"]["reason"])
            args = (self.root / "arguments").read_text().splitlines()
            self.assertEqual({a.rsplit("/", 1)[-1] for a in args if a.startswith("--require=")},
                             {helpers[source] for source in pair})
            (self.root / "arguments").unlink()
            launches = (self.root / "launches").read_text().splitlines()
            self.assertEqual(len(launches), i + 1)
            self.assertEqual((self.root / "entries").read_text().splitlines(), launches)

    def test_withdraw_extension_after_review(self):
        # The shell fixture also records the untouched argv. With HUNIN_XDEBUG
        # run the same contract against the actual PHP CLI and extension.
        extension = self.root / "reviewed.so"
        script = self.root / "work.php"
        ran = self.root / "ran"
        if os.environ.get("HUNIN_XDEBUG"):
            from pathlib import Path
            program = "php"
            extension.write_bytes(Path(os.environ["HUNIN_XDEBUG"]).read_bytes())
            script.write_text(
                "<?php file_put_contents('ran', $argv[1], FILE_APPEND); usleep(130000);"
            )
        else:
            program = str(self.root / "php")
            (self.root / "php").write_text('#!/bin/sh\nexec /bin/sh "$@"\n')
            (self.root / "php").chmod(0o700)
            extension.write_bytes(b"reviewed")
            script.write_text('printf "%s" "$1" >> ran\nsleep .13\n')
        required = dict(
            mode="prepared", cwd=str(self.root), argv=[program, str(script), "A"],
            function="work", xdebug=str(extension), sources=["process", "php.calls"],
        )
        optional = dict(required, sources=["process", dict(id="php.calls", optional=True)])
        method = dict(cases=[dict(name="first", plan=optional),
                             dict(name="second", plan=dict(optional, argv=[program, str(script), "B"]))])
        both = self.run_op("preview", plan=required)
        one = self.run_op("preview", plan=optional)
        scheduled = self.run_op("schedule", method=method)
        self.assertTrue(both["admissible"])
        self.assertTrue(one["sources"][1]["available"])
        extension.unlink()
        self.run_op("record", request="both", plan=required, preview=both, reject=True)
        missing = self.run_op("preview", plan=optional)
        extension.write_bytes(b"replaced")
        self.run_op("record", request="replacement", plan=optional, preview=one, reject=True)
        self.run_op("record", request="expansion", plan=optional, preview=missing, reject=True)
        extension.unlink()
        self.run_op("record", request="changed", plan=dict(optional, interval_ms=10),
                    preview=one, reject=True)
        self.run_op("experiment", request="other", method=method,
                    preview=dict(scheduled, project="wrong"), reject=True)
        self.assertFalse(ran.exists())
        owner = self.run_op("record", request="one", plan=optional, preview=one)["id"]
        result = self.wait(owner)
        self.assertEqual(result["status"], "complete", result.get("summary"))
        process, lost = result["summary"]["sources"]
        self.assertEqual(process["status"], "complete")
        self.assertGreater(process["observations"], 0)
        self.assertEqual(lost["id"], "php.calls")
        self.assertEqual(lost["status"], "unavailable")
        self.assertIn("xdebug", lost["reason"])
        self.assertEqual(ran.read_text(), "A")
        owner = self.run_op("experiment", request="pair", method=method, preview=scheduled)["id"]
        result = self.wait(owner)
        self.assertEqual(result["status"], "complete", result.get("summary"))
        self.assertEqual(ran.read_text(), "AAB")

    def test_required_helper_keeps_the_hook_in_either_order(self):
        path = self.root / "script.py"
        path.write_text("pass")
        offers = ["python.wall", dict(id="python.cprofile", optional=True)]
        for sequence in (offers, offers[::-1]):
            plan = dict(mode="prepared", argv=[sys.executable, str(path)], sources=sequence)
            review = self.run_op("preview", plan=plan)
            self.assertTrue(review["admissible"])
            self.assertEqual([s["available"] for s in review["sources"]],
                             [s == "python.wall" for s in sequence])

    def start(self, label, allow_failure=False):
        self.script = self.root / "work"
        self.script.write_text('echo "$1" >> ran\nsleep .45\n')
        self.log = self.root / "ran"
        plan = dict(cwd=str(self.root), sources=["process"], interval_ms=60)
        shell = "/bin/bash" if sys.platform == "darwin" else "/bin/sh"
        cases = [dict(name=x, plan=dict(plan, argv=[shell, str(self.script), x])) for x in "AB"]
        method = {"cases": cases}
        if allow_failure:
            method["continue_on"] = ["failed"]
            for case in cases:
                case["plan"]["checks"] = {"exit_code": 0}
        self.owner = self.run_op("experiment", method=method, request=label)["id"]
        self.until(lambda item: self.log.exists() and self.log.read_text() == "A\n")

    def until(self, accepted):
        end = time.monotonic() + 6
        while time.monotonic() < end:
            item = self.run_op("get", id=self.owner)
            if accepted(item):
                return item
            time.sleep(0.025)
        self.fail(str(item))

    def pause(self):
        self.start("before")
        self.run_op("control", id=self.owner, action="pause", request="pause", timeout_ms=4000)
        paused = self.until(lambda item: item["status"] == "paused")
        self.assertEqual(paused["next"], 1)
        self.assertEqual(self.log.read_text(), "A\n")
        return paused["version"]

    def test_private_arguments_are_bound_but_omitted_from_history(self):
        script = self.root / "silent.sh"
        script.write_text('test "$1" = custom && test "$3" = hidden && sleep .15')
        shell = "/bin/bash" if sys.platform == "darwin" else "/bin/sh"
        plan = dict(
            argv=[shell, str(script), "custom", "--password", "hidden", "--token=masked"],
            redact_args=[2],
            stdin="private input",
            env={"PASSWORD": "obscured"},
        )
        preview = self.run_op("preview", plan=plan)
        revised = dict(plan, argv=[*plan["argv"][:-1], "--token=other"])
        self.run_op("record", request="revised", plan=revised, preview=preview, reject=True)
        r = self.run_op("record", plan=plan, request="private", preview=preview)
        self.assertEqual(self.wait(r["id"])["status"], "complete")
        history = self.run_op("history", id=r["id"])
        for secret in ["hidden", "custom", "masked", "obscured", "private input"]:
            self.assertNotIn(secret, str(history))

    def test_resume_uses_original_owner_and_one_position(self):
        version = self.pause()
        self.run_op("resume", id=self.owner, expected_version="wrong", request="bad", reject=True)
        kwargs = dict(id=self.owner, expected_version=version, request="resume")
        with concurrent.futures.ThreadPoolExecutor(2) as pool:
            a, b = pool.map(lambda _: self.run_op("resume", **kwargs), range(2))
        self.assertEqual(a, b)
        self.run_op("resume", id=self.owner, expected_version=version, request="again", reject=True)
        self.assertEqual(self.wait(self.owner)["status"], "complete")
        self.assertEqual(self.log.read_text(), "A\nB\n")

    def test_resume_rejects_a_restored_pause_after_the_next_trial_ran(self):
        version = self.pause()
        path = self.project / "project.sqlite"
        copy = self.root / "prior.sqlite"
        with closing(sqlite3.connect(path)) as active, closing(sqlite3.connect(copy)) as earlier:
            active.backup(earlier)
            prior = dict(id=self.owner, expected_version=version)
            self.run_op("resume", request="first", **prior)
            self.assertEqual(self.wait(self.owner)["status"], "complete")
            self.assertEqual(self.log.read_text(), "A\nB\n")
            # Restore in place. The store binding is unchanged and the
            # project again has B marked unstarted, with no resume receipt.
            earlier.backup(active)
        state = self.run_op("get", id=self.owner)
        self.assertEqual(state["positions"][1]["status"],"unstarted")
        for request in ["first","fresh"]:
            message = self.run_op("resume",request=request,reject=True,**prior)
            self.assertIn("position", message)
            self.run_op("request", request=request, reject=True)
        self.assertEqual(self.run_op("get",id=self.owner),state)
        self.assertEqual(self.log.read_text(), "A\nB\n")

    def test_resume_rechecks_inputs(self):
        version = self.pause()
        self.script.write_text("echo invalid >> ran")
        self.run_op("resume", id=self.owner, expected_version=version, request="resume")
        self.assertTrue(self.wait(self.owner)["summary"]["unstarted_step"])
        self.assertEqual(self.log.read_text(), "A\n")

    def test_stop_overrides_continue_after_failed_checks(self):
        self.start("can-continue", allow_failure=True)
        r = self.run_op("control", id=self.owner, action="stop", request="stop")
        self.assertEqual(self.wait(r["id"])["status"], "delivered")
        item = self.wait(self.owner)
        self.assertEqual(item["status"], "stopped")
        self.assertEqual(len(item["links"]), 1)
        self.assertEqual(self.log.read_text(), "A\n")

    def test_stop_admission_finishes_only_current(self):
        self.start("stop")
        self.run_op("control", id=self.owner, action="stop_admission", request="no-more")
        item = self.wait(self.owner)
        self.assertEqual(item["status"], "stopped")
        self.assertEqual(len(item["links"]), 1)
        self.assertEqual(self.run_op("get", id=item["links"][0])["status"], "complete")
        self.assertEqual(self.log.read_text(), "A\n")

    def test_cancel_is_bound_to_an_owned_attempt(self):
        self.start("cancel")
        trial = self.run_op("get", id=self.owner)["links"][0]
        self.run_op(
            "control",
            id=self.owner,
            action="cancel",
            trial=self.owner,
            request="wrong",
            reject=True,
        )
        r = self.run_op("control", id=self.owner, action="cancel", trial=trial, request="ok")
        self.assertEqual(self.wait(r["id"])["status"], "delivered")
        self.assertEqual(self.wait(self.owner)["status"], "stopped")
        self.assertEqual(self.log.read_text(), "A\n")


if __name__ == "__main__":
    unittest.main()
