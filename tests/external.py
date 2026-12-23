"""A persistent target belongs to the caller, including on stop or timeout."""

import json
import os
import statistics
import socket
import struct
import subprocess
import sys
import time
import unittest

from workspace import BIN, Client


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

    def warm_method(self, scope):
        case = dict(name="live", warmups=2, plan=dict(pid=os.getpid(), interval_ms=40),
                    external=dict(boundary="one request", timeout_ms=5000, warmup_scope=scope,
                                  warmup_checks=dict(checksum=1777, completed_work=1)))
        return dict(cases=[case], repetitions=2, max_launches=0,
                    checks=[dict(field="external.report.checksum", equals=1777)])

    def test_warmed_process_is_reused_without_counting_warmup_samples(self):
        for scope in ["case","block","attempt","target"]:
            method = self.warm_method(scope)
            preview = self.run_op("schedule", method=method)
            self.assertEqual(preview["max_launches"],0)
            self.assertEqual(preview["external_operations"],4 if scope in ("case","target") else 6)
        self.assertEqual(preview["preparations"],2)
        self.assertEqual(preview["external_wait_budget_ms"],20000)
        self.assertEqual(preview["trials"][1]["warmed_by"],0)
        self.owner = self.run_op("experiment",method=method,preview=preview,request="start")["id"]
        log = self.root / "work"
        ids = []
        for index,role in enumerate(["warmup","warmup","measure","measure"]):
            current = self.awaiting(ids[-1] if ids else None)
            ids.append(current)
            ext = self.run_op("get",id=self.owner)["external"]
            self.assertEqual(ext["phase"],role)
            self.assertEqual(ext["position"],int(index == 3))
            self.signal(current,"begin",f"begin{index}")
            with log.open("a") as f:
                f.write(f"{os.getpid()} {current} {role}\n")
            self.signal(current,"finish",f"end{index}",
                        report=dict(completed_work=1,checksum=sum(range(60))+7,outcome=True))
        closed = self.wait(self.owner)
        self.assertEqual(closed["status"],"complete")
        self.assertEqual(len(set(ids)),4)
        self.assertEqual(len(log.read_text().splitlines()),4)
        self.assertEqual(closed["positions"][0]["recordings"],ids[:3])
        self.assertEqual(closed["positions"][1]["recordings"],ids[3:])
        self.assertEqual([h["actual"]["recording"] for h in closed["history"]],ids[2:])
        for rid in ids[:2]:
            warmup = self.run_op("get",id=rid)
            self.assertTrue(warmup["warmup"])
            self.assertEqual(warmup["summary"]["execution"]["external"]["phase"],"warmup")
            self.assertTrue(all(check["passed"] for check in warmup["summary"]["checks"]))
        self.signal(ids[0],"begin","again",reject=True)

    def test_missing_warmup_output_blocks_measurement_even_on_continuation(self):
        method = self.warm_method("target")
        method["continue_on"]=["failed"]
        self.owner = self.run_op("experiment",method=method,request="run")["id"]
        current = self.awaiting()
        self.signal(current,"begin","begin")
        self.signal(current,"finish","finish",report=dict(completed_work=1,outcome=True))
        closed = self.run_op("wait", id=self.owner, expected_exit=1)
        self.assertEqual(closed["positions"][0]["status"],"preparation_failed")
        self.assertEqual(closed["positions"][0]["recordings"],[current])
        self.assertEqual(closed["positions"][1]["status"],"unstarted")
        actual = closed["history"][0]["actual"]
        self.assertEqual(actual["phase"],"warmup")
        self.assertTrue(any(check.get("available") is False for check in actual["checks"]))

    def test_replacing_a_warmed_target_prevents_the_next_request(self):
        def launch():
            return subprocess.Popen([sys.executable, "-I", "-c", "import sys; sys.stdin.read()"],
                                    stdin=subprocess.PIPE)

        method = self.warm_method("target")
        with launch() as first:
            try:
                method["cases"][0]["plan"]["pid"] = first.pid
                method["cases"][0]["warmups"] = 1
                self.owner = self.run_op("experiment",method=method,request="begin")["id"]
                current = None
                for index in range(2):
                    current = self.awaiting(current)
                    self.signal(current,"begin",f"begin{index}")
                    if index == 1:
                        self.run_op("control",id=self.owner,action="pause",request="pause",
                                    timeout_ms=5000)
                    self.signal(current,"finish",f"finish{index}",
                                report=dict(outcome=True,completed_work=1,checksum=1777))
                until = time.monotonic() + 5
                while time.monotonic() < until:
                    item = self.run_op("get",id=self.owner)
                    if item["status"] == "paused":
                        break
                    time.sleep(0.02)
                self.assertEqual(item["status"],"paused")
            finally:
                first.stdin.close()
        with launch() as replacement:
            try:
                self.run_op("resume",request="resume",id=self.owner,expected_version=item["version"])
                result = self.wait(self.owner)
                self.assertEqual(len(result["history"]),1)
                self.assertEqual(result["positions"][1]["status"],"unstarted")
                self.assertEqual(result["positions"][1]["recordings"],[])
                self.assertTrue(result["summary"]["unstarted_step"])
                self.assertIsNone(replacement.poll())
            finally:
                replacement.stdin.close()

    def test_shared_warmup_cannot_cover_different_operations(self):
        method = self.warm_method("target")
        case = method["cases"][0]
        other = dict(case, name="other",external=dict(case["external"],boundary="another unit"))
        method["cases"].append(other)
        self.run_op("schedule",method=method,reject=True)
        self.run_op("experiment",method=method,request="invalid",reject=True)
        self.assertEqual(self.run_op("status")["experiments"],[])

    def test_first_use_and_warmed_balanced_pairs_from_independent_receipts(self):
        # The same two implementations execute one fresh work item per trial.
        # Only a declared warmup may have populated its per-item cache.
        builds = {}
        for name, calculation in [("A","sum(range(60))"),("B","59*60//2")]:
            build = self.root / (name + ".py")
            build.write_text(f"""import sys
cache = {{}}
for request in sys.stdin:
    slot, rid = request.split()
    prior = slot in cache
    cache[slot] = {calculation} + 7
    with open(sys.argv[1],"a") as log:
        print("{name}", slot, rid, int(prior), cache[slot], file=log)
    print(cache[slot],flush=True)
""")
            builds[name] = build
        log = self.root / "operations"
        saved = []
        witnesses = []
        for warmups in [0,1]:
            log.write_text("")
            workers = {name:subprocess.Popen([sys.executable,"-I",str(build),str(log)],
                       stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
                       for name, build in builds.items()}
            try:
                cases = [dict(name=name,warmups=warmups,
                              plan=dict(pid=worker.pid,inputs=[str(builds[name])]),
                              external=dict(boundary="decode",timeout_ms=5000))
                         for name,worker in workers.items()]
                analysis = dict(field="external.interval_ns",pair_by="pair",summary="median",
                                required_checks=["external.report.checksum"])
                method = dict(cases=cases,repetitions=2,order="balanced",budget=4,max_launches=0,
                              checks=[dict(field="external.report.checksum",equals=1777)],
                              comparison=dict(a="A",b="B",method=analysis))
                preview = self.run_op("schedule",method=method)
                self.assertEqual(log.read_text(),"")
                order = [t["case"] for t in preview["trials"]]
                self.assertEqual(order,["A","B","B","A"])
                intent = dict(method=method,preview=preview,request=f"balanced-{warmups}")
                self.owner = self.run_op("experiment",**intent)["id"]
                raw = dict(A=[],B=[])
                records = dict(A=[],B=[])
                expected = []
                current = None
                for slot, name in enumerate(order):
                    for step in range(warmups+1):
                        current = self.awaiting(current)
                        if len(expected)==2:
                            # Discard the reply. A fresh CLI must resolve it before dispatching work.
                            req = dict(request="begin-"+current,id=self.owner,trial=current,boundary="begin")
                            subprocess.run([str(BIN),"--project",str(self.project),"--json","signal","-"],
                                           input=json.dumps(req),text=True,check=True,timeout=5,
                                           stdout=subprocess.DEVNULL)
                            start = self.run_op("request",request=req["request"])
                            self.assertEqual(start.pop("current_status"),"active")
                            self.assertEqual(start["state"],"working")
                            self.assertEqual(self.run_op("experiment",**intent)["id"],self.owner)
                            self.assertEqual(self.run_op("signal",**req),start)
                        else:
                            start = self.signal(current,"begin","begin-"+current)
                        worker = workers[name]
                        print(slot,current,file=worker.stdin,flush=True)
                        checksum = int(worker.stdout.readline())
                        finish = self.signal(current,"finish","finish-"+current,
                                             report=dict(completed_work=1,outcome=True,checksum=checksum))
                        expected.append(f"{name} {slot} {current} {step} 1777")
                        if step == warmups:
                            raw[name].append(finish["host_monotonic_ns"]-start["host_monotonic_ns"])
                            records[name].append(current)
                self.assertEqual(self.wait(self.owner)["status"],"complete")
                self.assertEqual(log.read_text().splitlines(),expected)
                args = dict(a=[dict(experiment=self.owner,case="A")],
                            b=[dict(experiment=self.owner,case="B")],method=analysis)
                result = self.run_op("compare_saved",**args)
                self.assertFalse(result["retrospective"])
                self.assertEqual(result["unit"],"ns")
                self.assertEqual(result["decision"],"inconclusive")
                self.assertEqual(result["difference"],statistics.median(raw["B"])-statistics.median(raw["A"]))
                diffs = [b-a for a,b in zip(raw["A"],raw["B"])]
                self.assertEqual([p["difference"] for p in result["paired"]["pairs"]],diffs)
                for arm in ["a","b"]:
                    rows = result[arm]["included"]
                    self.assertEqual([r["_recording"] for r in rows],records[arm.upper()])
                stored = self.run_op("save_comparison", **args,revision=result["view"],
                                     request=f"save-{warmups}")
                saved.append(stored["id"])
                witnesses.append(result["paired"])
            finally:
                for worker in workers.values():
                    worker.stdin.close()
                    worker.wait(timeout=5)
                    worker.stdout.close()
        before = log.read_bytes()
        for key,paired in zip(saved,witnesses):
            self.assertEqual(self.run_op("get",id=key)["result"]["paired"],paired)
        self.assertEqual(log.read_bytes(),before)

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
