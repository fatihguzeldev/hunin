"""Run bundled writers through independent processes and reopen their evidence."""

import sys
import unittest

from workspace import Client


class Signals(Client):
    def test_guidance_identifies_build_inputs_and_queries_actual_outputs(self):
        guide = self.run_op("sdk", language="python")
        for path, body in guide["files"].items():
            (self.root / path).write_text(body, encoding="utf-8")
        plan = dict(guide["plan"], cwd=str(self.root))
        plan["argv"][0] = sys.executable
        key = self.run_op("record", plan=plan, request="guided")["id"]
        self.assertEqual(self.wait(key)["status"], "complete")
        for read in guide["verification"]:
            args = dict(read["arguments"], id=key)
            rows = self.run_op(read["operation"], **args)["rows"]
            self.assertTrue(rows)
            if args["source"] == "sdk":
                self.assertEqual([row["value"] for row in rows], [1777])
        for language, required in [
            ("csharp", ["out/Probe.runtimeconfig.json", "out/Probe.deps.json"]),
            ("typescript", ["probe.mts", "hunin.d.mts", "hunin.mjs"]),
            ("browser-typescript", ["probe.ts", "hunin.d.ts"]),
            ("linux-wall", ["wall.c", "wall.o", "probe.rs"]),
            ("macos-unwind", ["unwind.c", "unwind.o", "probe.rs"]),
        ]:
            example = self.run_op("sdk", language=language)
            self.assertTrue(set(required) <= set(example["plan"]["inputs"]))
            self.assertEqual(len(example["bundle_sha256"]), 64)
        for language, alias in [("python", "cpython"), ("csharp", "dotnet")]:
            self.assertEqual(
                self.run_op("sdk", language=language)["plan"],
                self.run_op("sdk", language=alias)["plan"],
            )
        cuda = self.run_op("sdk", language="cuda")
        self.assertTrue(all(read["arguments"]["limit"] >= 32 for read in cuda["verification"]))

    def capture(self, body, *, partial=False):
        files = self.run_op("sdk", language="python")["files"]
        (self.root / "hunin.py").write_text(files["hunin.py"])
        script = "import sys\nfrom hunin import observe\n" + body
        (self.root / "signal.py").write_text(script)
        plan = dict(
            argv=[sys.executable, "signal.py"],
            mode="prepared",
            cwd=str(self.root),
            inputs=["hunin.py"],
            sources=["sdk"],
            checks={"stdout": "1777\n", "exit_code": 0, "sdk": {"verified": True}},
        )
        self.handle = self.run_op("record", request="signals", plan=plan)["id"]
        item = self.wait(self.handle)
        self.assertEqual(item["status"], "partial" if partial else "complete", item["summary"])
        self.assertTrue(all(c["passed"] for c in item["summary"]["checks"]))
        return item["summary"]["sources"][0]

    def rows(self, **query):
        return self.run_op("query", id=self.handle, source="sdk", query=query)["rows"]

    def test_concurrent_reads_share_name_and_id_but_only_one_completes(self):
        source = self.capture(
            """
from socket import socketpair
from threading import Thread, Barrier

ready = Barrier(3,timeout=4)
results = []
def read(sock):
    with sock:
        sock.settimeout(3)
        observe("start","read",operation="same")
        ready.wait()
        with sock.makefile("rb") as incoming:
            data = incoming.read(4)
        if data:
            results.append(int(data))
            observe("end","read",operation="same",links=[{
                "from":{"transfer":"first"}, "to":{"operation":"same"}, "type":"receive"
            }])

left, first = socketpair()
right, second = socketpair()
workers = [Thread(target=read,args=(sock,)) for sock in (left,right)]
for worker in workers: worker.start()
ready.wait()
observe("mark","sent",links=[{
    "from":{"task":"write"}, "to":{"transfer":"first"}, "type":"send"
}])
with first, second: first.sendall(b"1777")
for worker in workers: worker.join()
observe("check","verified",results==[1777])
sys.stdout.buffer.write(str(results[0]).encode() + b"\\n")
""",
            partial=True,
        )
        self.assertEqual(len(source["open_operations"]), 1)
        ops = self.rows(op="operations")
        self.assertCountEqual([o["status"] for o in ops], ["paired", "incomplete"])
        self.assertEqual(len({o["producer"] for o in ops}), 2)
        paired = next(o for o in ops if o["status"] == "paired")
        observed = self.rows(where=dict(producer=paired["producer"]))
        self.assertEqual([r["sequence"] for r in observed], [1, 2])
        self.assertEqual(paired["duration"], observed[1]["source_ns"] - observed[0]["source_ns"])
        links = self.rows(op="relations", node={"transfer": "first"})
        self.assertCountEqual([r["link"]["type"] for r in links], ["send", "receive"])
        self.assertTrue(all(r["link"]["authority"] == "application" for r in links))

    def test_declared_quantities_and_task_scopes(self):
        self.capture("""
for kind,task in [("start","a"),("start","b"),("end","b"),("end","a")]:
    observe(kind,"work",operation="same",task=task)
for kind in ["increment","total","gauge"]: observe(kind,"amount",1,"bytes")
observe("custom","packet", {"data":{"size":1777}, "missing":None},
        fields={"value.data.size":{"unit":"bytes","meaning":"response length"}})
observe("check","verified",True)
sys.stdout.buffer.write(b"1777\\n")
""")
        ops = self.rows(op="operations")
        self.assertCountEqual([o["task"] for o in ops if o["status"] == "paired"], ["a", "b"])
        self.assertEqual(
            [r["kind"] for r in self.rows(where={"name": "amount"})],
            ["increment", "total", "gauge"],
        )
        declarations = self.rows(op="fields")
        quantity = next(r for r in declarations if r["path"] == "value.data.size")
        self.assertEqual((quantity["unit"], quantity["meanings"]), ("bytes", ["response length"]))
        selected = self.rows(
            where={
                "fields.value.data.size.meaning": "response length",
                "value.data.size": {"unit": "bytes", "min": 1000},
            }
        )
        self.assertEqual([r["name"] for r in selected], ["packet"])
        self.assertIn("missing", selected[0]["value"])
        self.assertIsNone(selected[0]["value"]["missing"])

    def test_check_population_is_declared_and_pinned_before_launch(self):
        sdk = self.run_op("sdk", language="python")
        (self.root / "hunin.py").write_text(sdk["files"]["hunin.py"])
        script = self.root / "results.py"
        script.write_text("""from hunin import observe
with open("starts", "a") as f: print("start", file=f)
for ok in (False, True):
    observe("check", "valid", ok)
    observe("check", "stable", True)
""")
        plan = dict(
            argv=[sys.executable, str(script)],
            mode="prepared",
            cwd=str(self.root),
            inputs=["hunin.py"],
            sources=["sdk"],
            checks={"exit_code": 0, "sdk": {"valid": True, "stable": True}},
        )
        latest = self.run_op("preview", plan=plan)
        self.assertEqual(latest["sdk_check_scope"], {"valid": "latest", "stable": "latest"})
        for bad in ({"unknown": "all"}, {"valid": "first"}, "all"):
            self.run_op("preview", plan=dict(plan, sdk_check_scope=bad), reject=True)
        all_reports = dict(plan, sdk_check_scope={"valid": "all", "stable": "all"})
        self.run_op("record", request="wrong", preview=latest, plan=all_reports, reject=True)
        self.assertFalse((self.root / "starts").exists())
        for scope, verdict in (("all", "failed"), ("one", "conflicting"), ("latest", "passed")):
            active = dict(plan, sdk_check_scope={"valid": scope, "stable": scope})
            preview = self.run_op("preview", plan=active)
            key = self.run_op("record", plan=active, preview=preview, request=scope)["id"]
            failed = verdict != "passed"
            item = self.run_op("wait", id=key, timeout_ms=10000, expected_exit=int(failed))
            reopened = self.run_op("get", id=key, expected_exit=int(failed))
            self.assertEqual(item["summary"]["checks"], reopened["summary"]["checks"])
            checks = {c["name"]: c for c in item["summary"]["checks"]}
            valid = checks["sdk.valid"]
            self.assertEqual((valid["scope"], valid["verdict"]), (scope, verdict))
            self.assertEqual(valid["passed"], not failed)
            self.assertEqual(valid["accepted_values"], 2)
            self.assertEqual(valid["unequal_values"], 1)
            self.assertEqual(valid["selected"]["sequence"], 1 if failed else 3)
            self.assertEqual(valid["actual"], not failed)
            self.assertEqual(checks["sdk.stable"]["passed"], scope != "one")
            self.assertEqual(
                checks["sdk.stable"]["verdict"], "conflicting" if scope == "one" else "passed"
            )
            self.assertEqual(checks["sdk.stable"]["accepted_values"], 2)
            self.assertTrue(checks["exit_code"]["passed"])
        self.assertEqual((self.root / "starts").read_text().splitlines(), ["start"] * 3)

    def test_complete_checks_withhold_an_answer_on_lost_delivery(self):
        script = self.root / "partial.py"
        script.write_text("""import json, os
with open(os.environ["HUNIN_SDK"],"a") as stream:
    print(json.dumps(dict(kind="check",name="done",value=True,pid=os.getpid(),sequence=2)),file=stream)
""")
        plan = dict(
            argv=[sys.executable, str(script)],
            mode="prepared",
            cwd=str(self.root),
            sources=["sdk"],
            checks={"sdk": {"done": True}},
            sdk_check_scope={"done": "all"},
        )
        key = self.run_op("record", request="partial", plan=plan)["id"]
        item = self.run_op("wait", id=key, timeout_ms=5000, expected_exit=1)
        (check,) = item["summary"]["checks"]
        self.assertIs(check["actual"], True)
        self.assertFalse(check["passed"])
        self.assertEqual(check["verdict"], "unavailable")
        self.assertFalse(check["exited_with_clean_stream"])

    def test_producer_identity_does_not_rewrite_or_steal_a_local_event_id(self):
        self.capture(
            """
import os, json
with open(os.environ['HUNIN_SDK'],'a') as sink:
    for writer, local, value in (('x',1,2), (7,1,4), ('7',1,8), (None,'["x",1]',16)):
        event = dict(kind="increment", name="transfer", unit="bytes", value=value,
                     pid=os.getpid(), event_id=local, sequence=1)
        if writer is not None:
            event["producer"]=writer
        print(json.dumps(event), file=sink)
observe("check","verified",True)
sys.stdout.buffer.write(b"1777\\n")
"""
        )
        rows = self.rows(where={"name": "transfer"})
        self.assertEqual(
            [(r.get("producer"), r["event_id"]) for r in rows],
            [("x", 1), (7, 1), ("7", 1), (None, '["x",1]')],
        )
        self.assertEqual(len({r["_origin"] for r in rows}), 4)
        self.assertEqual(sum(r["value"] for r in rows), 30)

    def test_malformed_events_and_truncated_tail_do_not_hide_output(self):
        source = self.capture(
            """
import os
observe("event","before")
observe("custom","bad", {"n":1}, fields={"value.n":{"unit":123}})
observe("mark","bad link",links=[{"type":"send"}])
observe("start","reading",operation="one")
observe("start","reading",operation="one")
observe("end","reading",operation="one")
observe("end","reading",operation="missing")
observe("check","verified", True)
sys.stdout.buffer.write(b"1777\\n")
with open(os.environ["HUNIN_SDK"],"ab") as sink:
    sink.write(b"x" * (16*1024*1024))
""",
            partial=True,
        )
        self.assertTrue(source["truncated"])
        self.assertEqual(source["stream_byte_limit"], 16 * 1024 * 1024)
        self.assertEqual(source["undelivered_tail"], "unknown")
        self.assertEqual(
            {i["reason"] for i in source["rejected_boundary_examples"]},
            {"duplicate operation start", "unmatched operation end"},
        )
        self.assertEqual(
            [r["name"] for r in self.rows()], ["before", "reading", "reading", "verified"]
        )
        self.assertEqual(len(self.rows(op="operations")), 1)
        self.assertTrue(self.rows(op="relations"))


if __name__ == "__main__":
    unittest.main()
