"""Admission decisions must match the commands observed outside Hunin."""

import concurrent.futures
from contextlib import closing
import os
import sqlite3
import sys
import time
import unittest

from workspace import Client


class Discovery(Client):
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
