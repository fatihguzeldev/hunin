"""Run bundled writers through independent processes and reopen their evidence."""

import sys
import unittest

from workspace import Client


class Signals(Client):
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
