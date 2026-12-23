"""Observe two concurrent HTTP/2 streams without accessing the server trace."""

import json
import os
from pathlib import Path
import socket
import subprocess

from workspace import Client
import unittest


class GoIO(Client):
    def build_peer(self, adapter):
        files = self.run_op("sdk", language="go")["files"]
        for name in ("hunin.go", adapter + ".go"):
            (self.root / name).write_text(files[name])
        peer = Path(__file__).with_name("fixtures") / (adapter + "_peer.go")
        (self.root / "main.go").write_bytes(peer.read_bytes())
        inputs = ["main.go", "hunin.go", adapter + ".go"]
        exe = self.root / ("peer.exe" if os.name == "nt" else "peer")
        subprocess.run(
            ["go", "build", "-o", str(exe), *inputs], cwd=self.root, check=True, timeout=90
        )
        return dict(
            argv=[str(exe)],
            inputs=inputs,
            cwd=str(self.root),
            mode="prepared",
            sources=["sdk"],
            checks={"exit_code": 0, "stdout": "1777\n"},
        )

    def test_file_lifetime_queued_short_read_and_reused_streams(self):
        plan = self.build_peer("io")
        payload = b"private_data" * 64
        peer_log = []
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen(2)
            listener.settimeout(10)
            plan["argv"].append("127.0.0.1:%d" % listener.getsockname()[1])
            rid = self.run_op("record", plan=plan, request="io")["id"]
            with listener.accept()[0] as first, listener.accept()[0] as second:
                for turn in range(2):
                    for i, conn in enumerate((first, second)):
                        conn.settimeout(5)
                        size = len(payload) - i * 100 - turn
                        data = bytearray()
                        while len(data) < size:
                            chunk = conn.recv(size - len(data))
                            self.assertTrue(chunk)
                            data.extend(chunk)
                        self.assertEqual(data, payload[:size])
                        peer_log.append((conn.getpeername(), i, len(data)))
                        conn.sendall(data)
        item = self.wait(rid)
        self.assertEqual(item["status"], "complete", item["summary"])
        self.assertEqual((self.root / "private_file").read_bytes(), bytes(13) + payload)
        rows = self.run_op("query", id=rid, source="sdk", limit=500)["rows"]
        self.assertNotIn("private_", json.dumps(rows))

        def select(name, kind="end"):
            return [r for r in rows if r["name"] == name and r["kind"] == kind]

        handles = {r["task"]: r["value"] for r in select("io.adopt", "event")}
        self.assertEqual(len({v["handle"] for v in handles.values()}), 5)
        for r in rows:
            self.assertEqual(r["value"]["handle"], handles[r["task"]]["handle"])
        self.assertEqual(select("file.write")[0]["value"]["result"], "closed")
        self.assertEqual(select("file.write_at", "start")[0]["value"]["offset"], 13)
        self.assertEqual(select("file.write_at")[0]["value"]["bytes"], len(payload))
        (queued,) = select("file.submit_read_at", "event")
        full, short = select("file.read_at")
        self.assertEqual(full["value"]["bytes"], len(payload))
        self.assertNotEqual(queued["operation"], full["operation"])
        self.assertLess(queued["sequence"], full["sequence"])
        self.assertEqual(queued["operation"], short["operation"])
        self.assertEqual(queued["value"]["requested"], len(payload) + 11)
        self.assertEqual(queued["value"]["offset"], 13)
        self.assertEqual(short["value"]["result"], "eof")
        self.assertTrue(short["value"]["short"])
        self.assertEqual(short["value"]["bytes"], len(payload))
        self.assertNotIn("local", handles["stream-0"])
        self.assertNotIn("peer", handles["stream-0"])
        host, port = peer_log[1][0]
        self.assertEqual(handles["stream-1"]["local"], f"{host}:{port}")
        for i in (0, 1):
            total = sum(n for addr, index, n in peer_log if index == i)
            for name in ("net.write", "net.read"):
                self.assertEqual(
                    sum(r["value"]["bytes"] for r in select(name) if r["task"] == f"stream-{i}"),
                    total,
                )
        self.assertEqual(select("net.read")[-1]["value"]["result"], "deadline")
        ops = self.run_op("query", id=rid, source="sdk", query={"op": "operations"})["rows"]
        self.assertEqual(len(ops), sum(r["kind"] == "end" for r in rows))
        self.assertTrue(all(o["status"] == "paired" for o in ops))

    def test_shared_connection_and_independent_cancellation(self):
        plan = self.build_peer("http")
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
