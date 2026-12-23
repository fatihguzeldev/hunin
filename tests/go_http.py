"""Observe two concurrent HTTP/2 streams without accessing the server trace."""

import json
import os
from pathlib import Path
import subprocess

from workspace import Client
import unittest


class HTTP(Client):
    def test_shared_connection_and_independent_cancellation(self):
        files = self.run_op("sdk", language="go")["files"]
        for name in ("hunin.go", "http.go"):
            (self.root / name).write_text(files[name])
        peer = Path(__file__).with_name("fixtures") / "http_peer.go"
        (self.root / "main.go").write_bytes(peer.read_bytes())
        inputs = ["main.go", "hunin.go", "http.go"]
        exe = self.root / ("peer.exe" if os.name == "nt" else "peer")
        subprocess.run(["go", "build", "-o", str(exe), *inputs], cwd=self.root, check=True)
        plan = dict(
            argv=[str(exe)],
            inputs=inputs,
            cwd=str(self.root),
            mode="prepared",
            sources=["sdk"],
            checks={"exit_code": 0, "stdout": "1777\n"},
        )
        rid = self.run_op("record", plan=plan, request="h2")["id"]
        item = self.wait(rid)
        self.assertEqual(item["status"], "complete", item["summary"])
        self.assertTrue(all(c["passed"] for c in item["summary"]["checks"]))
        log = (self.root / "peer.jsonl").read_text().splitlines()
        first, sent, last, extra = map(json.loads, log)
        self.assertEqual((extra["path"], extra["result"]), ("/again", "sent"))
        self.assertEqual(
            [first["result"], sent["result"], last["result"]], ["started", "sent", "cancelled"]
        )
        self.assertEqual({e["peer"] for e in (first, sent, last)}, {first["peer"]})
        self.assertEqual({e["protocol"] for e in (first, sent, last)}, {"HTTP/2.0"})
        self.assertEqual([first["path"], sent["path"], last["path"]], ["/slow", "/fast", "/slow"])
        rows = self.run_op("query", id=rid, source="sdk", limit=100)["rows"]
        self.assertNotIn("private_", json.dumps(rows))

        def values(name):
            return [r["value"] for r in rows if r["name"] == "http." + name]

        initial, reused, again = values("assigned")
        self.assertEqual(again["local"], extra["peer"])
        self.assertEqual(again["connection"], reused["connection"])
        self.assertFalse(initial["reused"])
        self.assertTrue(reused["reused"])
        self.assertEqual(initial["connection"], reused["connection"])
        self.assertEqual(initial["local"], first["peer"])
        self.assertEqual(initial["local"], reused["local"])
        self.assertEqual([v["result"] for v in values("tls_done")], ["ok"])
        self.assertEqual([v["result"] for v in values("connect_done")], ["ok"])
        self.assertEqual(len(values("wrote_request")), 3)
        self.assertEqual(len(values("first_response_byte")), 2)
        self.assertEqual(
            sum(v["bytes"] for v in values("read")), sent["written"] + extra["written"]
        )
        self.assertEqual(values("read")[-1]["result"], "eof")
        fast, slow, followup = (r for r in rows if r["kind"] == "end")
        self.assertEqual((fast["task"], fast["value"]["status"]), ("fast", 200))
        self.assertEqual((slow["task"], slow["value"]["result"]), ("slow", "cancelled"))
        ops = {r["task"]: r["operation"] for r in [fast, slow, followup]}
        self.assertEqual(set(ops), {"fast", "slow", "again"})
        self.assertEqual(len(set(ops.values())), 3)
        for r in rows:
            self.assertEqual(r["operation"], ops[r["task"]])
        intervals = self.run_op("query", id=rid, source="sdk", query={"op": "operations"})["rows"]
        self.assertEqual([i["status"] for i in intervals], ["paired"] * 3)


if __name__ == "__main__":
    unittest.main()
