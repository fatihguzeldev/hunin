"""A persistent target belongs to the caller, including on stop or timeout."""

import os
import socket
import struct
import subprocess
import sys
import time
import unittest

from workspace import Client


class External(Client):
    @unittest.skipUnless(sys.platform == "darwin", "libproc")
    def test_empty_descriptor_list_is_observed(self):
        script = "import os,time; os.closerange(0, 4096); time.sleep(5)"
        with subprocess.Popen([sys.executable, "-c", script], stdout=subprocess.PIPE) as child:
            try:
                self.assertEqual(child.stdout.read(), b"")
                plan = dict(pid=child.pid, sources=["macos.sockets", "macos.nettop"], duration_ms=150)
                rid = self.run_op("record", request="empty", plan=plan)["id"]
                item = self.wait(rid)
                rows = self.run_op("query", id=rid, source="macos.sockets")["rows"]
                self.assertTrue(rows, item["summary"])
                for row in rows:
                    self.assertEqual(row["name"], "socket_snapshot")
                    self.assertEqual(row["descriptors_scanned"], 0)
                    self.assertEqual(row["observed_inet_descriptors"], 0)
                empty = self.run_op("query", id=rid, source="macos.nettop")["rows"]
                self.assertTrue(empty, item["summary"])
                summary = next(s for s in item["summary"]["sources"] if s["id"] == "macos.nettop")
                self.assertIn(summary["coverage"], ("unknown", "partial"))
                for row in empty:
                    self.assertEqual(row["name"], "socket_snapshot")
                    self.assertFalse(row["process_summary"])
                    self.assertNotIn("bytes_in", row)
            finally:
                child.terminate()

    @unittest.skipUnless(sys.platform in ("darwin", "linux"), "libproc and procfs")
    def test_socket_snapshot_does_not_consume_or_sum_payloads(self):
        mac = sys.platform == "darwin"
        source = "macos.sockets" if mac else "linux.sockets"
        metric = "receive_queue_bytes" if mac else "rx_sequence_bytes"
        inventory = self.run_op("discover", mode="attach", observation="network")
        self.assertIn(source, [s["id"] for s in inventory["sources"]])
        data = b"z" * 1777
        with socket.socket(socket.AF_INET6 if mac else socket.AF_INET) as listener:
            # A dual-stack Darwin fd holds an IPv4 PCB for this connection.
            if mac:
                listener.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_V6ONLY, 0)
            listener.bind(("::ffff:127.0.0.1" if mac else "127.0.0.1", 0))
            port = listener.getsockname()[1]
            listener.listen()
            with socket.create_connection(("127.0.0.1", port), 2) as client, listener.accept()[0] as peer:
                peer.settimeout(2)
                client.sendall(data)
                self.assertEqual(peer.recv(len(data), socket.MSG_PEEK | socket.MSG_WAITALL), data)
                local, remote = peer.getsockname(), peer.getpeername()
                plan = dict(pid=os.getpid(), sources=[source], duration_ms=300, interval_ms=50)
                preview = self.run_op("preview", plan=plan)
                self.assertEqual(preview["effects"]["launches"], 0)
                rid = self.run_op("record", request="queue", plan=plan, preview=preview)["id"]
                item = self.wait(rid)
                self.assertEqual(item["status"], "stopped", item["summary"])
                self.assertEqual(peer.recv(len(data), socket.MSG_WAITALL), data)
        where = dict(name="socket_queue", local_port=port, state="established")
        rows = self.run_op("query", id=rid, source=source, query=dict(where=where))["rows"]
        self.assertGreater(len(rows), 1)
        for row in rows:
            self.assertEqual(row["pid"], os.getpid())
            self.assertEqual(row["local_address"], local[0])
            self.assertEqual((row["remote_address"], row["remote_port"]), remote[:2])
            self.assertEqual(row[metric], len(data))
            self.assertLessEqual(row["read_start_ns"], row["time_ns"])
        query = dict(where=where, op="total", field=metric)
        error = self.run_op("query", reject=True, id=rid, source=source, query=query)
        self.assertIn("additive", error)
        field = "observed_inet_descriptors" if mac else "matched_sockets"
        query = dict(where=dict(name="socket_snapshot"), op="total", field=field)
        error = self.run_op("query", reject=True, id=rid, source=source, query=query)
        self.assertIn("additive", error)

    @unittest.skipUnless(sys.platform in ("darwin", "linux"), "nettop and TCP_INFO")
    def test_tcp_transport_on_parallel_cancelled_and_reused_connections(self):
        # Only the child clients belong to the target. Count delivered payloads
        # independently in this process. A reset must leave the other client usable.
        script = """
import socket, sys
address = ("127.0.0.1", int(sys.argv[1]))
with socket.create_connection(address, 10) as a, socket.create_connection(address, 10) as b:
    a.sendall(b"unique-payload" * 1000)
    b.sendall(b"w" * 811)
    try:
        b.recv(1)
    except ConnectionResetError:
        a.sendall(b"x" * 4096)
    else:
        raise RuntimeError("expected cancellation")
    sys.stdin.readline()
"""
        mac = sys.platform == "darwin"
        source = "macos.nettop" if mac else "linux.sockets"
        inventory = self.run_op("discover", mode="attach", observation="network")
        entry = next(s for s in inventory["sources"] if s["id"] == source)
        self.assertTrue(entry["live_change"])
        if mac:
            self.assertIn("/usr/bin/nettop", entry["setup"])

        def read(child, phase):
            plan = dict(pid=child.pid, sources=[source], duration_ms=220, interval_ms=60)
            preview = self.run_op("preview", plan=plan)
            self.assertEqual(preview["effects"]["launches"], 0)
            if mac:
                self.assertIn("/usr/bin/nettop", str(preview))
            rid = self.run_op("record", request=phase, plan=plan, preview=preview)["id"]
            result = self.wait(rid)
            rows = self.run_op("query", id=rid, source=source)["rows"]
            self.assertTrue(rows, result["summary"])
            self.assertNotIn("unique-payload", str(rows))
            if mac:
                query = dict(where=dict(name="process_traffic"), op="total", field="bytes_out")
                error = self.run_op("query", reject=True, id=rid, source=source, query=query)
                self.assertIn("additive", error)
            return rows

        with socket.socket() as listener:
            listener.settimeout(5)
            listener.bind(("127.0.0.1", 0))
            address, port = listener.getsockname()
            listener.listen()
            args = [sys.executable, "-c", script, str(port)]
            with subprocess.Popen(args, stdin=subprocess.PIPE) as child:
                try:
                    with listener.accept()[0] as a, listener.accept()[0] as b:
                        for peer in (a, b):
                            peer.settimeout(3)
                        data = b"unique-payload" * 1000
                        self.assertEqual(a.recv(len(data), socket.MSG_WAITALL), data)
                        self.assertEqual(b.recv(811, socket.MSG_WAITALL), b"w" * 811)
                        first, second = a.getpeername()[1], b.getpeername()[1]
                        parallel = read(child, "parallel")
                        b.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
                        b.close()
                        self.assertEqual(a.recv(4096, socket.MSG_WAITALL), b"x" * 4096)
                        reused = read(child, "reused")
                        child.stdin.close()
                        self.assertEqual(child.wait(timeout=3), 0)
                finally:
                    if child.poll() is None:
                        child.terminate()

        for rows, expected in [
            (parallel, {first: len(data), second: 811}),
            (reused, {first: len(data) + 4096}),
        ]:
            found = set()
            for row in rows:
                self.assertEqual(row["pid"], child.pid)
                self.assertLessEqual(row["read_start_ns"], row["time_ns"])
                if row["name"] == "process_traffic":
                    self.assertEqual(row["scope"], "process")
                    if rows is parallel:
                        self.assertEqual(row["bytes_out"], sum(expected.values()))
                if row.get("protocol") != "tcp":
                    continue
                if mac:
                    self.assertEqual(row["remote_endpoint"], f"{address}:{port}")
                    sender = int(row["local_endpoint"].split(":")[-1])
                    self.assertEqual(row["units"]["rtt_avg"], "ms")
                    self.assertEqual(row["bytes_out"], expected[sender])
                    self.assertEqual(row["bytes_in"], 0)
                else:
                    self.assertEqual(row["remote_port"], port)
                    sender = row["local_port"]
                    info = row.get("tcp_info", {})
                    if not info:
                        self.assertIn("tcp_info_unavailable", row)
                    if "tcpi_bytes_sent" in info.get("cumulative", {}):
                        self.assertEqual(info["cumulative"]["tcpi_bytes_sent"], expected[sender])
                found.add(sender)
            self.assertEqual(found, set(expected))

    def test_targets_and_comparison_fields_require_matching_boundaries(self):
        launch = dict(argv=[sys.executable, "-c", "pass"], sources=[])
        interval = dict(field="external.interval_ns")
        cases = [dict(name=name, plan=launch) for name in ("a", "b")]
        method = dict(cases=cases, comparison=dict(a="a", b="b", method=interval))
        self.run_op("schedule", method=method, reject=True)
        persistent = dict(pid=os.getpid())
        self.run_op(
            "schedule",
            method=dict(cases=[dict(name="a", plan=dict(persistent, duration_ms=120))]),
            reject=True,
        )
        boundary = dict(boundary="request", timeout_ms=500)
        cases[0].update(plan=persistent, external=boundary)
        self.run_op("schedule", method=method, reject=True)
        cases[1].update(plan=persistent, external=boundary)
        self.assertEqual(self.run_op("schedule", method=method)["max_launches"], 0)
        interval["independent"] = True
        self.run_op("schedule", method=method, reject=True)
        method["comparison"]["method"] = dict(field="duration_ns")
        self.run_op("schedule", method=method, reject=True)

    def launch(self, timeout=5000, repetitions=2):
        case = dict(
            name="live",
            plan=dict(pid=os.getpid(), interval_ms=120),
            external=dict(boundary="one request", timeout_ms=timeout),
        )
        method = dict(
            cases=[case],
            repetitions=repetitions,
            max_launches=0,
            checks=[{"field": "external.report.checksum", "equals": 1777}],
        )
        preview = self.run_op("schedule", method=method)
        self.assertEqual(preview["max_launches"], 0)
        self.owner = self.run_op(
            "experiment", request="start", method=method, preview=preview
        )["id"]

    def awaiting(self, previous=None):
        end = time.monotonic() + 5
        while time.monotonic() < end:
            item = self.run_op("get", id=self.owner)
            signal = item.get("external", {})
            if signal.get("state") == "waiting" and signal["recording"] != previous:
                return signal["recording"]
            time.sleep(0.025)
        self.fail(str(item)[:800])

    def signal(self, trial, boundary, name, **opts):
        return self.run_op(
            "signal",
            request=name,
            trial=trial,
            boundary=boundary,
            id=self.owner,
            **opts,
        )

    def test_two_operations_on_one_process(self):
        self.launch()
        prior = None
        for n in range(2):
            current = self.awaiting(prior)
            self.signal(current, "finish", f"early{n}", reject=True)
            if prior:
                self.signal(prior, "begin", "stale", reject=True)
            receipt = self.signal(current, "begin", f"begin{n}")
            self.assertEqual(self.signal(current, "begin", f"begin{n}"), receipt)
            self.signal(current, "begin", f"again{n}", reject=True)
            checksum = sum(range(60)) + 7
            self.signal(
                current,
                "finish",
                f"end{n}",
                report=dict(completed_work=1, checksum=checksum, outcome=True),
            )
            prior = current
        item = self.wait(self.owner)
        self.assertEqual(item["status"], "complete")
        outcomes = [t["actual"] for t in item["history"]]
        self.assertEqual(len(outcomes), 2)
        self.assertEqual(outcomes[0]["target"], outcomes[1]["target"])
        self.assertNotEqual(outcomes[0]["recording"], outcomes[1]["recording"])
        self.assertTrue(
            all(r["external"]["interval_ns"] > 0 and not r["exited"] for r in outcomes)
        )

        comparison = self.run_op(
            "compare_saved",
            a=[dict(experiment=self.owner, case="live", position=0)],
            b=[dict(experiment=self.owner, case="live", position=1)],
            method=dict(field="external.interval_ns", independent=True),
        )
        self.assertEqual(comparison["shared_targets"], [outcomes[0]["target"]])
        self.assertTrue(comparison["descriptive_only"])
        self.assertEqual(comparison["decision"], "inconclusive")
        self.assertTrue(comparison["comparable"])

    def test_expiration_does_not_manufacture_completion(self):
        self.launch(400)
        current = self.awaiting()
        item = self.wait(self.owner)
        self.assertEqual(item["status"], "stopped")
        self.assertEqual(item["external"]["state"], "expired")
        self.signal(current, "begin", "expired", reject=True)
        self.assertEqual(item["positions"][1]["status"], "unstarted")

    def test_bad_report_blocks_next_boundary(self):
        self.launch()
        current = self.awaiting()
        self.signal(current, "begin", "one")
        self.signal(
            current, "finish", "no-count", report=dict(outcome=True), reject=True
        )
        self.signal(
            current,
            "finish",
            "two",
            report=dict(outcome=True, completed_work=1, checksum=0),
        )
        item = self.wait(self.owner)
        self.assertEqual(item["status"], "partial")
        self.assertFalse(item["history"][0]["passed"])
        self.assertEqual(item["positions"][1]["status"], "unstarted")


if __name__ == "__main__":
    unittest.main()
