"""End-to-end checks against the distributed binary in isolated projects."""

import base64
import concurrent.futures
import hashlib
import json
import os
from contextlib import closing
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(
    os.environ.get(
        "HUNIN_BIN", ROOT / "target" / "debug" / ("hunin.exe" if os.name == "nt" else "hunin")
    )
)


class Client(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.project = self.root / "store"
        self.identity = self.run_op("init")["project"]

    def run_op(self, op, *, reject=False, expected_exit=0, **args):
        result = subprocess.run(
            [str(BIN), "--project", str(self.project), "--json", op, "-"],
            input=json.dumps(args),
            capture_output=True,
            text=True,
            timeout=30,
        )
        if reject:
            self.assertNotEqual(result.returncode, 0, result.stdout)
            return result.stderr
        self.assertEqual(result.returncode, expected_exit, result.stderr + result.stdout)
        return json.loads(result.stdout)

    def wait(self, handle):
        item = self.run_op("wait", id=handle, timeout_ms=10000)
        self.assertFalse(item.get("timed_out"), item)
        return item


class Workspace(Client):
    def test_snapshot_time_bounds(self):
        plan = dict(
            pid=os.getpid(), sources=["process", "threads"], duration_ms=300, interval_ms=40
        )
        rid = self.run_op("record", request="bounds", plan=plan)["id"]
        report = self.wait(rid)
        for source in plan["sources"]:
            rows = self.run_op("query", id=rid, source=source)["rows"]
            self.assertTrue(rows, report["summary"])
            for row in rows:
                self.assertEqual(row["time_bounds"], [row["read_start_ns"], row["time_ns"]])
                self.assertEqual(row["sampling_period_ns"], 40_000_000)

        def readings(**query):
            return self.run_op(
                "query", id=rid, source="process", query=dict(where={"name": "cpu_time"}, **query)
            )

        points = readings()["rows"]
        self.assertGreater(len(points), 1)
        first, last = points[0], points[-1]
        start, end = first["time_bounds"]
        self.assertLess(start, end)
        self.assertEqual(readings(interval=[start, end + 1])["rows"], [first])
        for interval in ([end, end + 1], [start, end]):
            result = readings(interval=interval)["result"]
            self.assertEqual(result["included"], 0)
            self.assertEqual(result["indeterminate"], 1)

        counter = dict(continuous=True, extended=True)
        rate = readings(op="rate", counter=counter)["rows"][0]
        self.assertIsNone(rate["rate"])
        self.assertEqual(rate["change"], last["value"] - first["value"])
        self.assertEqual(
            rate["duration_bounds"], [last["read_start_ns"] - end, last["time_ns"] - start]
        )

        # A read_start_ns field alone never changed the meaning of an imported timestamp.
        legacy = dict(name="cpu_time", read_start_ns=10, time_ns=20)
        old = self.run_op("contribute", request="old", source="legacy", rows=[legacy])["id"]
        selected = self.run_op("query", id=old, query=dict(interval=[20, 21]))["rows"]
        self.assertEqual(len(selected), 1)
        self.assertNotIn("time_bounds", selected[0])

    def test_work_between_periodic_samples(self):
        guide = self.run_op("sdk", language="python")
        (self.root / "hunin.py").write_text(guide["files"]["hunin.py"])
        script = self.root / "between.py"
        script.write_text(
            """import json, time
from hunin import observe

with open("observed.jsonl", "x") as log:
    for i in range(12):
        time.sleep(0.035)
        begin = time.monotonic_ns()
        checksum = sum(range(60)) + 7
        end = time.monotonic_ns()
        print(json.dumps([i,begin,end,checksum]), file=log, flush=True)
        observe("value","checksum",checksum,"count",operation=str(i))
time.sleep(0.1)
print(checksum)
"""
        )
        plan = dict(
            mode="prepared",
            argv=[sys.executable, str(script)],
            cwd=str(self.root),
            inputs=["hunin.py", "between.py"],
            sources=["process", "sdk"],
            interval_ms=100,
            checks={"exit_code": 0},
        )
        preview = self.run_op("preview", plan=plan)
        r = self.run_op("record", request="between", preview=preview, plan=plan)["id"]
        result = self.wait(r)
        anchor = result["summary"]["execution"]["clock_anchor"]
        log = [json.loads(line) for line in (self.root / "observed.jsonl").read_text().splitlines()]
        sdk = self.run_op("query", id=r, source="sdk")["rows"]
        self.assertEqual(len(log), 12)
        self.assertEqual(
            [(str(i), 1777) for i in range(12)], [(e["operation"], e["value"]) for e in sdk]
        )
        samples = [
            row
            for row in self.run_op("query", id=r, source="process")["rows"]
            if row["name"] == "cpu_time"
        ]
        interior = []
        for i, start, end, checksum in log:
            self.assertEqual(checksum, 1777)
            lower = start - anchor["host_ns"] + anchor["session_lower_ns"]
            upper = end - anchor["host_ns"] + anchor["session_upper_ns"]
            if any(
                left["time_ns"] < lower <= upper < right["read_start_ns"]
                for left, right in zip(samples, samples[1:])
            ):
                interior.append(i)
        self.assertTrue(interior, "no operation proven to lie between process readings")

    def test_authority_and_saved_population(self):
        rows = [{"queue": {"delay": v}, "secret": "do not disclose"} for v in range(103)]
        r = self.run_op("contribute", request="r", source="producer", rows=rows)
        record = r["id"]
        page = self.run_op("query", id=record, limit=1)
        sel = self.run_op(
            "save",
            id=record,
            title="all",
            request="s",
            revision=page["revision"],
            query={"limit": 1},
            dependencies={"driver": "a", "check": "passed"},
        )["id"]
        preserved = self.run_op("get", id=sel)
        self.assertEqual(len(preserved["result"]["rows"]), 103)
        self.assertEqual(len(preserved["result"]["result"]["inputs"]), 103)
        assessment = dict(
            id=sel, target="build", purpose="compare", current={"driver": "b", "check": "withdrawn"}
        )
        self.assertEqual(self.run_op("relevance", **assessment)["assessment"], "changed")
        policy = self.root / "access.json"

        def permit(items):
            policy.write_text(json.dumps({"project": self.identity, "items": items}))

        with patch.dict(os.environ, {"HUNIN_SCOPE_FILE": str(policy)}):
            permit({record: True, sel: True})
            self.assertEqual(self.run_op("relevance", **assessment)["assessment"], "inconclusive")
            earlier = self.run_op("query", id=record, limit=1)
            permit({record: {"sources": {"producer": ["queue.delay"]}}, sel: True})
            for name in ("get", "history", "read"):
                self.run_op(
                    name, id=sel, reject=True, **({"pointer": "/result"} if name == "read" else {})
                )
            self.run_op("query", id=record, cursor=earlier["cursor"], reject=True)
            self.run_op("remove_preview", id=record, reject=True)
            self.run_op(
                "export", id=record, request="denied", path=str(self.root / "denied"), reject=True
            )
            self.assertFalse((self.root / "denied").exists())
            self.run_op("space", reject=True)
            restricted = self.run_op("query", id=record)
            self.assertNotIn("do not disclose", json.dumps(restricted))
            self.assertEqual(restricted["rows"][0]["queue.delay"], 0)
            self.assertEqual(self.run_op("status", search="do not disclose")["total"], 0)
            permit({})
            self.assertEqual(self.run_op("status")["total"], 0)
        self.assertEqual(self.run_op("get", id=sel), preserved)

    def test_count_reference_pages_keep_the_original_revision(self):
        rec = self.run_op(
            "contribute",
            request="partial",
            source="api",
            rows=[{"event_id": i, "worker": i % 2} for i in range(40)],
            close=False,
        )
        selected = dict(id=rec["id"], query=dict(op="count", where={"worker": 1}, max_bytes=512))
        count = self.run_op("query", **selected)
        group = count["rows"][0]
        self.assertEqual(group["value"], 20)
        self.assertGreater(group["omitted_count"], 0)
        self.assertEqual(group["omitted_count"] + len(group["refs"]), 20)
        self.run_op(
            "contribute",
            request="later",
            id=rec["id"],
            source="api",
            rows=[{"event_id": 41, "worker": 1}],
        )
        self.assertEqual(self.run_op("query", **selected)["rows"][0]["value"], 21)
        selected["query"].update(op="references", max_bytes=4096)
        pinned = dict(**selected, revision=count["revision"], limit=3)
        page = self.run_op("query", **pinned)
        refs = list(page["rows"])
        while page["cursor"]:
            page = self.run_op("query", **pinned, cursor=page["cursor"])
            refs.extend(page["rows"])
        self.assertEqual(len({r["_row"] for r in refs}), 20)
        self.assertEqual(refs[: len(group["refs"])], group["refs"])
        self.assertEqual([r["event_id"] for r in refs], list(range(1, 40, 2)))

    def test_tied_paths_pin_each_position_until_access_changes(self):
        def sample(i):
            frame = f"method-{i:04d}"
            return dict(event_id=i, stack=[frame, "shared", frame], value=1, unit="count")

        n = 1153
        rid = self.run_op(
            "contribute",
            request="ties",
            source="profile",
            rows=[sample(i) for i in range(n)],
            close=False,
        )["id"]
        absent = self.run_op(
            "contribute",
            request="no-stacks",
            source="profile",
            rows=[dict(event_id=i, value=1) for i in range(n + 1)] + [dict(event_id=0, value=2)],
        )["id"]
        policy = self.root / "policy.json"

        def permit(grant):
            policy.write_text(
                json.dumps(dict(project=self.identity, items={rid: grant, absent: grant}))
            )

        params = dict(id=rid, query=dict(op="paths", sort="inclusive"), limit=421)
        permit(True)
        with patch.dict(os.environ, HUNIN_SCOPE_FILE=str(policy)):
            first = self.run_op("query", **params)
        self.assertEqual(first["result"]["total_rows"], 3 * n)
        # A writer changes the result between pages, then adds a
        # contradictory report for one event while the reader is paging.
        self.run_op(
            "contribute",
            request="append",
            id=rid,
            source="profile",
            rows=[sample(n)],
            close=False,
        )
        self.assertEqual(self.run_op("query", **params)["result"]["total_rows"], 3 * (n + 1))
        with patch.dict(os.environ, HUNIN_SCOPE_FILE=str(policy)):
            page = self.run_op("query", **params, cursor=first["cursor"])
        self.run_op(
            "contribute", request="late", id=rid, source="profile", rows=[dict(sample(0), value=2)]
        )
        with patch.dict(os.environ, HUNIN_SCOPE_FILE=str(policy)):
            fresh = self.run_op("query", **params)
            self.assertEqual(fresh["rows"], [])
            self.assertTrue(fresh["result"]["conflicts"])
            rows = first["rows"] + page["rows"]
            while page["cursor"]:
                page = self.run_op("query", **params, cursor=page["cursor"])
                self.assertEqual(page["revision"], first["revision"])
                rows.extend(page["rows"])
            self.assertEqual(len(rows), 3 * n)
            actual = set()
            for row in rows:
                [source] = row["refs"]
                self.assertEqual(row["inclusive"], 1)
                self.assertEqual(len(row["stack"]), source["position"] + 1)
                actual.add((source["event_id"], source["position"]))
            self.assertEqual(actual, {(i, p) for i in range(n) for p in range(3)})
            permit(dict(sources=dict(profile=["value"])))
            self.run_op("query", **params, cursor=first["cursor"], reject=True)
            denied = self.run_op("query", **params, reject=True)
            self.assertEqual(denied, self.run_op("query", **dict(params, id=absent), reject=True))
            redacted = self.run_op("query", id=rid, limit=5)
            self.assertTrue(all("stack" not in r for r in redacted["rows"]))
            self.assertNotIn("method-", json.dumps(redacted))
            control = self.run_op("query", id=absent, limit=5)
            self.assertEqual(redacted["result"], control["result"])

    def test_revision_and_page_do_not_follow_a_diverged_backup(self):
        first = self.run_op(
            "contribute",
            request="open",
            source="counter",
            rows=[dict(name="setup", value=0)],
            close=False,
        )
        rid = first["id"]
        store = self.project / "project.sqlite"
        backup = self.root / "before.sqlite"
        with closing(sqlite3.connect(store)) as db, closing(sqlite3.connect(backup)) as prior:
            db.backup(prior)
        submission = dict(id=rid, source="counter", delivery="same")
        event = dict(name="S", event_id="s", producer=7, value=3)
        self.run_op("contribute", **submission, request="three", rows=[event])
        left = str(self.root / "left.json")
        self.run_op("export", id=rid, request="left", path=left)
        paged = self.run_op("query", id=rid, limit=1)
        revision = paged["revision"]
        selection = self.run_op(
            "save",
            id=rid,
            revision=revision,
            title="before",
            request="cite",
            query=dict(where=dict(name="S")),
        )
        original = self.project
        self.project = shutil.copytree(original, self.root / "detached")
        copied = self.project / "project.sqlite"
        digest = hashlib.sha256(copied.read_bytes()).digest()
        self.assertEqual(self.run_op("get", id=selection["id"])["result"]["rows"][0]["value"], 3)
        page = self.run_op("query", id=rid, cursor=paged["cursor"])
        self.assertEqual(page["rows"][0]["value"], 3)
        self.assertEqual(page["revision"], revision)
        marker = self.root / "unexpected"
        plan = dict(
            cwd=str(self.root),
            sources=["process"],
            argv=[sys.executable, "-c", "open('unexpected', 'w').close()"],
        )
        self.run_op("record", plan=plan, request="forbidden", reject=True)
        self.assertFalse(marker.exists())
        self.assertEqual(hashlib.sha256(copied.read_bytes()).digest(), digest)

        self.project = original
        with closing(sqlite3.connect(store)) as db, closing(sqlite3.connect(backup)) as prior:
            prior.backup(db)
        self.run_op(
            "contribute",
            **submission,
            request="thirty",
            rows=[dict(event, value=30), dict(event, producer="7", value=11)],
        )
        self.assertEqual(self.run_op("query", id=rid)["rows"][1]["value"], 30)
        self.run_op("query", id=rid, cursor=paged["cursor"], reject=True)
        self.run_op("query", id=rid, revision=revision, reject=True)
        self.run_op("get", id=selection["id"], reject=True)
        right = str(self.root / "right.json")
        self.run_op("export", id=rid, request="right", path=right)
        a = self.run_op("restore", request="a", path=left)["id"]
        b = self.run_op("restore", request="b", path=right)["id"]
        for first, second in [(a, b), (b, a)]:
            evidence = dict(id=first, also=[second])
            total = self.run_op("query", **evidence, query=dict(op="total", where=dict(name="S")))
            self.assertEqual(total["rows"], [])
            [conflict] = total["result"]["conflicts"]
            self.assertEqual({r["value"] for r in conflict["rows"]}, {3, 30})
            unaffected = self.run_op(
                "query", **evidence, query=dict(op="total", where=dict(producer="7"))
            )
            self.assertEqual(unaffected["rows"][0]["value"], 11)

    def test_external_delivery_selection_and_backup(self):
        rows = [{"value": v, "unit": "ns", "event_id": i} for i, v in enumerate([2, 30, 4])]
        r = self.run_op("contribute", request="one", source="api", rows=rows[:2], close=False)
        first = self.run_op("query", id=r["id"], limit=1)
        self.assertTrue(first["provisional"])
        self.run_op("contribute", request="two", id=r["id"], source="api", rows=rows[1:])
        tail = self.run_op("query", id=r["id"], cursor=first["cursor"])
        self.assertEqual(tail["revision"], first["revision"])
        self.assertEqual([x["value"] for x in tail["rows"]], [30])
        self.run_op("query", reject=True, id=r["id"], cursor=first["cursor"], query={"op": "total"})
        total = self.run_op("query", id=r["id"], query={"op": "total"})
        self.assertEqual(total["rows"][0]["value"], 36)
        self.assertEqual(total["result"]["reported"], 4)
        scope = self.run_op("remove_preview", id=r["id"])
        sel = self.run_op(
            "save", request="save", id=r["id"], revision=first["revision"], query={}, title="early"
        )
        self.run_op("remove", request="old", preview=scope, id=r["id"], reject=True)
        self.assertEqual(len(self.run_op("get", id=sel["id"])["result"]["rows"]), 2)
        self.run_op("investigate", request="link", links=[sel["id"]], title="latency")
        scope = self.run_op("remove_preview", id=r["id"])
        self.run_op("remove", request="fresh", preview=scope, id=r["id"])
        for op in ["get", "history"]:
            self.run_op(op, id=sel["id"], reject=True)

    def test_remove_one_original_preserves_projections_and_citations(self):
        path = self.root / "events.json"
        raw = b'[{"value":3},{"value":8}]'
        path.write_bytes(raw)
        owner = self.run_op("import", path=str(path), format="json", request="import")
        ref = dict(id=owner["id"], artifact=owner["original"]["id"])
        query = dict(**ref, query=dict(op="total"), revision=owner["revision"])

        def select(key):
            return self.run_op("save", **query, request=key, title=key)["id"]

        first = select("first")
        a, b = [self.run_op("investigate", title=k, links=[first], request=k)["id"]
                for k in ("alpha", "beta")]
        initial = self.run_op("remove_preview", **ref)
        self.assertEqual(set(initial["affected"]), {a,b,first})
        second = select("second")
        self.run_op("remove", id=owner["id"], request="stale", preview=initial, reject=True)
        self.assertEqual(base64.b64decode(self.run_op("original", **ref)["base64"]), raw)
        review = self.run_op("remove_preview", **ref)
        self.assertEqual(set(review["affected"]), {a,b,first,second})
        args = dict(id=owner["id"], request="remove", preview=review)
        for permissions in ["read","remove"]:
            with patch.dict(os.environ,HUNIN_PERMISSIONS=permissions):
                self.run_op("remove_preview", **ref, reject=True)
                self.run_op("remove", **args, reject=True)
        other = self.run_op("investigate",title="other",request="other")
        receipt = self.run_op("remove", **args)
        self.assertEqual(receipt, self.run_op("remove", **args))
        self.assertEqual(receipt["artifact"], ref["artifact"])
        self.assertEqual(self.run_op("space")["original_payload_bytes"], 0)
        self.assertEqual(path.read_bytes(),raw)
        self.run_op("original", **ref, revision=owner["revision"], reject=True)
        self.run_op("remove_preview", **ref, reject=True)
        self.run_op("export", **ref, path=str(self.root / "missing"), request="raw", reject=True)
        self.assertFalse((self.root / "missing").exists())
        self.assertEqual(self.run_op("query", **query)["rows"][0]["value"],11)
        for selected in [first,second,a,b]:
            opened = self.run_op("get", id=selected)
            issues = [i for i in opened["review"]["issues"] if i["issue"] == "original removed"]
            self.assertEqual([i["artifact"] for i in issues], [ref["artifact"]])
            if selected in (first,second):
                self.assertEqual(opened["result"]["rows"][0]["value"],11)
        changes = self.run_op("changes", id=owner["id"], **{"from":other["revision"]})
        self.assertEqual(changes["items"][0]["artifact"],ref["artifact"])
        bundle = self.root / "bundle"
        self.run_op("export", id=owner["id"], path=str(bundle), request="package")
        restored = self.run_op("restore", path=str(bundle), request="restored")
        original = self.run_op("get", id=restored["id"])["originals"][0]
        self.assertEqual(original["historical"]["removed_at"],receipt["revision"])
        restored_ref = dict(id=restored["id"],artifact=original["id"])
        self.run_op("original", **restored_ref, reject=True)
        self.assertEqual(len(self.run_op("query", **restored_ref)["rows"]),2)

    def test_original_rows_are_bound_to_recording_view_and_access(self):
        path = self.root / "events.json"
        path.write_bytes(b'[{"n":1,"secret":123},{"n":2,"secret":456}]')
        saved = self.run_op("import", request="load", path=str(path), format="json")
        rid = saved["id"]
        original = self.run_op("get", id=rid)["originals"][0]
        self.assertEqual(original["interpretation"], "complete")
        self.assertEqual(original["delivery"]["rows"], 2)
        query = dict(id=rid, artifact=original["id"], source="import", query=dict(op="rows"))
        page = self.run_op("query", limit=1, **query)
        self.assertEqual(page["rows"][0]["n"], 1)
        next_page = self.run_op("query", cursor=page["cursor"], limit=1, **query)
        self.assertEqual(next_page["rows"][0]["n"], 2)
        self.run_op(
            "query",
            id=rid,
            cursor=page["cursor"],
            query=query["query"],
            source="import",
            reject=True,
        )
        self.run_op("query", **dict(query, source="other"), reject=True)
        self.run_op("query", **dict(query, artifact=rid), reject=True)
        selection = self.run_op(
            "save", request="pin", title="decoded file", revision=page["revision"], **query
        )
        item = self.run_op("get", id=selection["id"])
        self.assertEqual(item["artifact"], original["id"])
        self.assertEqual([r["n"] for r in item["result"]["rows"]], [1, 2])
        policy = self.root / "policy.json"
        policy.write_text(
            json.dumps({"project": self.identity, "items": {rid: {"sources": {"import": ["n"]}}}})
        )
        with patch.dict(os.environ, {"HUNIN_SCOPE_FILE": str(policy)}):
            self.run_op("query", reject=True, **query)
            self.assertNotIn("secret", json.dumps(self.run_op("query", id=rid)))

            self.assertNotIn("originals", self.run_op("get", id=rid))
            policy.write_text(json.dumps({"project": self.identity, "items": {rid: True}}))
            self.assertEqual(self.run_op("get", id=rid)["originals"][0]["id"], original["id"])
            self.assertEqual(len(self.run_op("query", **query)["rows"]), 2)
        path.write_bytes(b"[]")
        empty = self.run_op("import", request="empty-file", path=str(path), format="json")
        result = self.run_op("query", id=empty["id"], artifact=empty["original"]["id"])
        self.assertEqual(result["rows"], [])

    def test_rejected_projection_preserves_the_exact_original(self):
        path = self.root / "reserved.json"
        raw = b'[{"value":3},{"_source":"forged"}]'
        path.write_bytes(raw)
        imported = self.run_op("import", request="invalid", path=str(path), format="json")
        self.assertEqual(imported["status"], "partial")
        self.assertEqual(self.run_op("query", id=imported["id"])["rows"], [])
        out = self.root / "original"
        self.run_op(
            "export",
            request="retained",
            id=imported["id"],
            artifact=imported["original"]["id"],
            path=str(out),
        )
        self.assertEqual(out.read_bytes(), raw)

    def test_out_of_order_delivery_and_later_contradiction(self):
        signal = dict(name="completed", target="worker-1", clock="producer")
        end = dict(
            **signal, start_ns=100, end_ns=200, batches=2, method="exact", collection="complete"
        )
        r1 = dict(**signal, event_id="a", time_ns=145, value=3)
        r2 = dict(**signal, event_id="b", time_ns=155, value=4)
        first = self.run_op(
            "contribute",
            source="requests",
            request="first",
            delivery="last",
            rows=[r2],
            sequence=1,
            completion=end,
            close=False,
        )
        rid = first["id"]
        query = dict(op="exact_count", completion="last")

        def count():
            return self.run_op("query", id=rid, query=query)

        self.assertEqual(count()["result"]["coverage"]["missing"], [0])
        self.assertEqual(count()["rows"], [])
        batch = dict(
            id=rid, source="requests", delivery="early", rows=[r1, r2], sequence=0, close=False
        )
        delivered = self.run_op("contribute", request="fill", **batch)
        same = self.run_op("contribute", request="retry", **batch)
        self.assertEqual(same["delivery"], delivered["delivery"])
        self.run_op("contribute", request="changed", reject=True, **dict(batch, sequence=3))
        self.run_op("contribute", request="duplicate", reject=True, **dict(batch, delivery="extra"))
        exact = count()
        self.assertEqual(exact["rows"], [{"count": 2}])
        self.assertTrue(exact["result"]["exact"])
        old = self.run_op(
            "save",
            request="answer",
            title="at completion",
            query=query,
            id=rid,
            revision=exact["revision"],
        )
        self.run_op(
            "contribute",
            request="conflict",
            **dict(batch, delivery="conflict", sequence=2, rows=[dict(r1, value=5)], close=True),
        )
        self.assertFalse(count()["result"]["exact"])
        self.assertEqual(count()["rows"], [])
        self.assertEqual(self.run_op("get", id=old["id"])["result"]["rows"], [{"count": 2}])
        self.assertEqual(
            self.run_op("query", id=rid, query=query, revision=exact["revision"]), exact
        )
        self.run_op(
            "contribute",
            request="too-late",
            reject=True,
            **dict(batch, delivery="late", sequence=3),
        )
        late = self.run_op("contribute", request="late", source="requests", late_for=rid, rows=[r1])
        self.assertEqual(self.run_op("get", id=late["id"])["links"], [rid])

    def test_portable_provenance_is_independent_of_producer_data(self):
        event = {"event_id": "a", "value": 3, "unit": "ns", "portable_origin": "from producer"}
        r = self.run_op("contribute", request="events", source="api", rows=[event, event])
        bundle = self.root / "events.json"
        self.run_op("export", request="export", id=r["id"], path=str(bundle))
        restored = self.run_op("restore", request="restore", path=str(bundle))
        for recording in [r["id"], restored["id"]]:
            total = self.run_op("query", id=recording, query={"op": "total"})
            self.assertEqual(total["rows"][0]["value"], 3)
            self.assertEqual(total["result"]["reported"], 2)
        rows = self.run_op("query", id=restored["id"])["rows"]
        self.assertEqual([row["portable_origin"] for row in rows], ["from producer"] * 2)
        self.assertNotEqual(
            rows[0]["_portable_origin"]["_row"], rows[1]["_portable_origin"]["_row"]
        )
        self.run_op(
            "contribute",
            request="claim",
            source="api",
            generation=rows[0]["_generation"],
            rows=[event],
            reject=True,
        )
        before = self.run_op("status")["revision"]
        original = json.loads(bundle.read_text())
        original["rows"][0]["value"] = 1337
        bundle.write_text(json.dumps(original))
        self.assertIn(
            "projection digest",
            self.run_op("restore", request="damaged", path=str(bundle), reject=True),
        )
        original.pop("projection_sha256")
        original["rows"][0]["value"] = 3
        original["rows"][0]["event_id"] = "forged"
        bundle.write_text(json.dumps(original))
        self.assertIn(
            "event identity",
            self.run_op("restore", request="identity", path=str(bundle), reject=True),
        )
        self.assertEqual(self.run_op("status")["revision"], before)
        original["rows"][0]["event_id"] = "a"
        bundle.write_text(json.dumps(original))
        legacy = self.run_op("restore", request="legacy", path=str(bundle))["id"]
        again = self.run_op("query", id=restored["id"], also=[legacy], query=dict(op="total"))
        self.assertEqual(again["rows"][0]["value"], 3)
        mixed = self.run_op("query", id=r["id"], also=[legacy], query=dict(op="total"))
        self.assertEqual(mixed["rows"], [])
        self.assertIn("imported", mixed["result"]["conflicts"][0]["reason"])
        transferred = str(self.root / "again.json")
        self.run_op("export", request="again", id=legacy, path=transferred)
        self.project = self.root / "elsewhere"
        self.run_op("init")
        direct = self.run_op("restore", request="direct", path=str(bundle))["id"]
        indirect = self.run_op("restore", request="indirect", path=transferred)["id"]
        combined = self.run_op("query", id=direct, also=[indirect], query=dict(op="total"))
        self.assertEqual(combined["rows"][0]["value"], 3)

    def test_restore_preserves_anonymous_delivery_boundaries(self):
        def bundle(label):
            record = self.run_op(
                "contribute",
                request="events",
                source="api",
                generation="shared-label",
                rows=[dict(session="shared", value=3), dict(session="shared", value=7)],
            )
            path = str(self.root / (label + ".json"))
            self.run_op("export", request=label, id=record["id"], path=path)
            return path

        left = bundle("left")
        self.project = self.root / "another"
        self.run_op("init")
        right = bundle("right")
        self.project = self.root / "elsewhere"
        self.run_op("init")
        copies = [
            self.run_op("restore", request=f"copy{i}", path=p)["id"]
            for i, p in enumerate((left, right))
        ]
        for rid in copies:
            result = self.run_op("query", id=rid, query=dict(op="total"))
            self.assertEqual(result["rows"][0]["value"], 10)
        generations = [
            self.run_op("query", id=rid, limit=1)["rows"][0]["_generation"] for rid in copies
        ]
        self.assertNotEqual(*generations)

    @unittest.skipUnless(hasattr(os, "mkfifo"), "requires a POSIX FIFO")
    def test_import_and_restore_do_not_block_on_named_pipes(self):
        pipe = self.root / "pipe"
        os.mkfifo(pipe)
        revision = self.run_op("status")["revision"]
        for op, args in [
            ("inspect", dict(format="json")),
            ("import", dict(format="json", request="load")),
            ("restore", dict(request="copy")),
        ]:
            self.assertIn(
                "regular file", self.run_op(op, path=str(pipe), reject=True, **args)
            )
        self.assertEqual(self.run_op("status")["revision"], revision)

    def test_file_selection(self):
        path = self.root / "input.json"
        rows = [
            {"time_ns": 1, "fields": {"worker": 1}, "secret": "unselected-canary"},
            {"time_ns": 2, "fields": {"worker": 2}, "value": 2**54 + 1},
            {"time_ns": 3, "fields": {"worker": 2}, "value": 7},
        ]
        raw = json.dumps(rows).encode()
        path.write_bytes(raw)
        before = self.run_op("status")
        read = dict(path=str(path), format="json", project=self.identity, limit=1)
        q = {"where": {"fields.worker": 2}}
        first = self.run_op("inspect", **read, query=q)
        proof = first["inspection"]
        self.assertEqual(proof["outside"], 1)
        self.assertEqual(proof["members"], 2)
        self.assertIsNone(proof["selected_unavailable"])
        page = self.run_op(
            "inspect", **read, query=q, cursor=first["cursor"]
        )
        self.run_op("inspect", **read, query={}, cursor=first["cursor"], reject=True)
        self.run_op("inspect", **read, query=dict(q,offset=1), reject=True)
        self.assertEqual(page["inspection"], proof)
        self.assertEqual(page["result"]["rows"][0]["value"], 7)
        write = dict(
            request="keep", project=self.identity, path=str(path), inspection=proof,
            title="worker 2", retention="selected",
        )
        with patch.dict(os.environ, HUNIN_PERMISSIONS="read"):
            self.run_op("save_inspection", **write, reject=True)
        for change in [
            {"project": "elsewhere"}, {"retention": "unknown"},
            {"inspection": dict(proof, query={})}, {"inspection": dict(proof, decoded="wrong")},
            {"inspection": dict(proof, query=dict(op="total", field="_index"))},
        ]:
            self.run_op("save_inspection", **{**write, **change}, reject=True)
        path.write_bytes(b"[]")
        self.run_op("inspect", **read, sha256=first["sha256"], reject=True)
        self.run_op("inspect", **read, query=q, cursor=first["cursor"], reject=True)
        self.assertIn("changed", self.run_op("save_inspection", **write, reject=True))
        self.assertEqual(before, self.run_op("status"))
        path.write_bytes(raw)
        receipt = self.run_op("save_inspection", **write)
        self.assertEqual(path.read_bytes(), raw)
        path.unlink()
        self.assertEqual(self.run_op("save_inspection", **write), receipt)
        self.assertEqual(receipt["retained"]["omitted"], 1)
        self.assertEqual(self.run_op("space")["original_payload_bytes"], 0)
        stored = self.run_op("get", id=receipt["recording"])
        self.assertEqual(stored["originals"], [])
        self.assertEqual(stored["original_indices"], [1, 2])
        item = self.run_op("get", id=receipt["id"])
        self.assertEqual(item["view"], receipt["revision"])
        self.assertEqual(item["result"]["inspection"], proof)
        self.assertEqual([row["value"] for row in item["result"]["rows"]], [2**54 + 1, 7])
        saved = self.run_op("query", id=receipt["recording"])["rows"]
        self.assertEqual(saved, item["result"]["rows"])
        self.assertEqual(
            [ref["_row"] for ref in item["result"]["result"]["inputs"]],
            [row["_row"] for row in saved],
        )
        for f in self.project.glob("project.sqlite*"):
            self.assertNotIn(b"unselected-canary", f.read_bytes())

    def test_large_temporary_field(self):
        path = self.root / "large.json"
        payload = "ı" * 1200
        path.write_text(json.dumps([{"details": {"key": payload}}]))
        read = dict(path=str(path), format="json")
        self.run_op("inspect", **read, query=dict(max_bytes=200), reject=True)
        page = self.run_op("inspect", **read, query=dict(op="references", max_bytes=200))
        row = page["result"]["rows"][0]
        field = dict(**read, sha256=page["sha256"], decoded=page["decoded"],
                     index=row["_index"], pointer="/details/key")
        for change in [dict(index=1), dict(sha256="stale"), dict(decoded="other")]:
            self.run_op("read_inspection", **{**field, **change}, reject=True)
        offset, content = 0, b""
        while offset is not None:
            part = self.run_op("read_inspection", **field, offset=offset, limit=799)
            self.assertTrue(part["temporary"])
            content += base64.b64decode(part["base64"])
            offset = part["next_offset"]
        self.assertEqual(json.loads(content), payload)
        self.assertEqual(self.run_op("space")["original_payload_bytes"], 0)

    def test_filtered_file_cannot_discard_counter_history_or_event_conflicts(self):
        read = dict(path=str(self.root / "counter.json"), format="json")
        path = Path(read["path"])
        cases = [
            ([dict(event_id=1, value=2), dict(event_id=1, value=8)], {"value": 2}),
            ([dict(time_ns=10*i, value=100+i*5, reset=i==1) for i in range(3)], {"reset": False}),
            ([dict(time_ns=10*i, value=v) for i, v in enumerate([100, 4, 110])],
             {"value": {"min": 100}}),
        ]
        for rows, where in cases:
            path.write_text(json.dumps(rows))
            view = self.run_op("inspect", **read, query={"where": where})
            self.assertTrue(view["inspection"]["selected_unavailable"])
            self.run_op("save_inspection", project=self.identity, request="omit",
                        inspection=view["inspection"], path=str(path), retention="selected",
                        reject=True)
        self.assertEqual(self.run_op("status")["recordings"], [])
        path.write_text('[{"event_id":null,"value":6},{"event_id":null,"value":6}]')
        self.run_op("inspect", **read, query={"op": "total"}, reject=True)
        path.write_text('[{"name":"work","value":1}]')
        view = self.run_op("inspect", **read, query={"op": "fields"})
        receipt = self.run_op("save_inspection", project=self.identity, request="fields",
                              inspection=view["inspection"], path=str(path), retention="selected")
        saved = self.run_op("get", id=receipt["id"])["result"]
        self.assertEqual([r["path"] for r in saved["rows"]], ["name", "value"])
        self.assertEqual(len(saved["rows"]), len(view["result"]["rows"]))

    def test_file_scope(self):
        path = self.root / "input.json"
        a = dict(time_ns=5, event_id=1, value=2, unit="ns", worker="one")
        b = dict(time_ns=7, event_id=2, value=3, unit="ns", worker="two")
        raw = json.dumps([a, a, b]).encode()
        path.write_bytes(raw)
        read = dict(path=str(path), format="json")
        timeline = self.run_op("inspect", **read, query={"op": "timeline"})
        track = timeline["result"]["rows"][0]["_timeline"]["track"]
        q = dict(op="total", field="value", unit="ns", track=track)
        preview = self.run_op("inspect", **read, query=q)
        self.assertEqual(preview["result"]["included"], 1)
        self.assertEqual(preview["inspection"]["members"], 2)
        write = dict(request="all", project=self.identity, path=str(path),
                     inspection=preview["inspection"], retention="original")
        receipt = self.run_op("save_inspection", **write)
        self.assertEqual(receipt["retained"]["original"]["sha256"], preview["sha256"])
        self.assertEqual(receipt["retained"]["rows"], 3)
        self.assertEqual(self.run_op("space")["original_payload_bytes"], len(raw))
        item = self.run_op("get", id=receipt["id"])
        self.assertEqual(item["query"]["track"]["_recording"], receipt["recording"])
        self.assertEqual(item["result"]["result"]["included"], 1)
        self.assertEqual(item["result"]["rows"][0]["value"], 2)
        path.write_text(json.dumps([a, {**a, "value": 10}]))
        preview = self.run_op("inspect", **read, query=dict(op="count", population="events",
                                                          where={"value": 2}))
        self.assertTrue(preview["inspection"]["selected_unavailable"])
        before = self.run_op("status")
        write.update(inspection=preview["inspection"], request="conflict", retention="selected")
        self.run_op("save_inspection", **write, reject=True)
        self.assertEqual(before, self.run_op("status"))

    def test_portability(self):
        original = self.root / "a.json"
        original.write_bytes(b'[{"value":9007199254740993}]')
        before = self.run_op("status")
        check = self.run_op("inspect", path=str(original), format="json")
        self.assertEqual(before, self.run_op("status"))
        original.write_bytes(b"[]")
        self.run_op(
            "import",
            request="stale",
            path=str(original),
            format="json",
            sha256=check["sha256"],
            reject=True,
        )
        raw = b'[{"value":9007199254740993}]'
        original.write_bytes(raw)
        r = self.run_op(
            "import", request="file", path=str(original), format="json", sha256=check["sha256"]
        )
        original.unlink()
        capacity = self.run_op("space")
        self.assertEqual(capacity["original_payload_bytes"], len(raw))
        self.assertEqual(capacity["outstanding_owners"], 0)
        self.assertGreater(capacity["filesystem_available_bytes"], 0)
        self.assertEqual(
            capacity["used_bytes"] + capacity["reusable_bytes"], capacity["project_file_bytes"]
        )
        output = self.root / "export"
        export = dict(id=r["id"], artifact=r["original"]["id"], path=str(output), request="out")
        receipt = self.run_op("export", **export)
        self.assertEqual(raw, output.read_bytes())
        self.assertEqual(receipt, self.run_op("export", **export))
        bundle = self.root / "portable.json"
        self.run_op("export", request="bundle", id=r["id"], path=str(bundle))
        self.project = self.root / "other"
        self.run_op("init")
        self.run_op("status", project=self.identity, reject=True)
        restored = self.run_op("restore", path=str(bundle), request="restore")
        self.assertEqual(
            self.run_op("query", id=restored["id"])["rows"][0]["value"], 9007199254740993
        )

        second = self.root / "again"
        self.run_op("export", id=restored["id"], request="again", path=str(second))
        copied = self.run_op("restore", path=str(second), request="copy")
        row = self.run_op("query", id=copied["id"])["rows"][0]
        self.assertEqual(row["_portable_origin"]["previous"]["_recording"], r["id"])
        invalid = json.loads(bundle.read_text())
        raw_only = json.loads(bundle.read_text())
        for key in ("delivery", "interpretation", "projected_rows"):
            raw_only["originals"][0]["metadata"].pop(key, None)
        bundle.write_text(json.dumps(raw_only))
        self.assertIn(
            "no projection",
            self.run_op("restore", path=str(bundle), request="raw-only", reject=True),
        )
        invalid["rows"][0]["_recording"] = "wrong recording"
        bundle.write_text(json.dumps(invalid))
        self.run_op("restore", path=str(bundle), request="untrusted", reject=True)

    @unittest.skipIf(os.name == "nt", "uses a POSIX workload")
    def test_retries_and_preparation(self):
        job = self.root / "job.sh"
        job.write_text('echo "$1" >> log\nsleep 0.12\n')
        plan = dict(
            argv=["/bin/bash" if sys.platform == "darwin" else "/bin/sh", str(job), "A"],
            cwd=str(self.root),
            sources=["process"],
        )
        preview = self.run_op("preview", plan=plan)
        job.write_text(job.read_text() + "# revised")
        self.run_op("record", request="stale", plan=plan, preview=preview, reject=True)
        log = self.root / "log"
        self.assertFalse(log.exists())
        with concurrent.futures.ThreadPoolExecutor(2) as pool:
            a, b = pool.map(lambda _: self.run_op("record", request="race", plan=plan), range(2))
        self.assertEqual(a["id"], b["id"])
        self.assertEqual(self.wait(a["id"])["status"], "complete")
        self.assertEqual(self.run_op("record", request="race", plan=plan)["id"], a["id"])
        self.assertEqual(self.run_op("request", request="race")["current_status"], "complete")
        self.assertEqual(log.read_text(), "A\n")
        changed = dict(
            plan, argv=["/bin/bash" if sys.platform == "darwin" else "/bin/sh", str(job), "B"]
        )
        self.run_op("record", request="race", plan=changed, reject=True)
        method = dict(
            cases=[dict(name="A", plan=plan), dict(name="B", plan=changed, warmups=1)],
            checks=[dict(field="stdout", equals="unexpected", due="trial")],
        )
        exp = self.run_op("experiment", method=method, request="pair")
        outcome = self.wait(exp["id"])
        self.assertEqual(outcome["summary"]["next"], 1)
        self.assertEqual(log.read_text(), "A\nA\n")
        method["checks"][0]["equals"] = ""
        preview = self.run_op("schedule", method=method)
        exp = self.run_op("experiment", request="allowed", method=method, preview=preview)
        outcome = self.wait(exp["id"])
        self.assertEqual(outcome["status"], "complete", outcome)
        self.assertEqual(log.read_text(), "A\nA\nA\nB\nB\n")

    def test_change_sources_in_place(self):
        plan = dict(pid=os.getpid(), interval_ms=20, duration_ms=5000)
        owner = self.run_op("record", request="attach", plan=plan)["id"]

        def change(key, action):
            args = dict(id=owner, request=key, action=action, source="process")
            handle = self.run_op("control", **args)["id"]
            self.assertEqual(self.run_op("control", **args)["id"], handle)
            return self.wait(handle)

        try:
            time.sleep(0.25)
            self.assertEqual(change("off", "remove_source")["status"], "applied")
            self.assertEqual(change("again", "remove_source")["status"], "refused")
            added = change("on", "add_source")
            self.assertEqual(added["status"], "applied")
            self.run_op(
                "control",
                id=owner,
                action="add_source",
                source="go.cpu",
                request="invalid",
                reject=True,
            )
            time.sleep(0.2)
        finally:
            self.run_op("control", id=owner, request="stop", action="stop")
            self.wait(owner)
        rows = self.run_op("query", id=owner, source="process", limit=1000)["rows"]
        self.assertEqual({row["_generation"] for row in rows}, {owner, added["id"]})

    def test_rolling_snapshot_edges(self):
        plan = dict(
            pid=os.getpid(), sources=["process"], interval_ms=40, duration_ms=5000, rolling={}
        )
        owner = self.run_op("record", request="edges", plan=plan)["id"]
        try:
            deadline = time.monotonic() + 2
            while True:
                time.sleep(0.08)
                try:
                    live = self.run_op("monitor", id=owner)
                except AssertionError as error:
                    if "no live monitoring data" in str(error) and time.monotonic() < deadline:
                        continue
                    raise
                if live.get("available_rows", 0) >= 4:
                    break
                self.assertLess(time.monotonic(), deadline, live)
            start, end = live["first_ns"], live["last_ns"]
            self.assertLess(start, end)
            metrics = live["metrics"].values()
            self.assertEqual(len(metrics), 2)
            for metric in metrics:
                bounds = [metric["read_start_ns"], metric["time_ns"]]
                self.assertEqual(metric["time_bounds"], bounds)
            save = self.run_op(
                "control", id=owner, request="save", action="save", start_ns=start, end_ns=end
            )
            saved = self.wait(save["id"])["outcome"]
        finally:
            self.run_op("control", id=owner, request="stop", action="stop")
            self.wait(owner)
        recording = saved["recording"]
        summary = self.run_op("get", id=recording)["summary"]
        self.assertEqual(summary["interval"], [start, end])
        self.assertEqual(summary["delivery"], "complete")
        self.assertEqual(summary["coverage"], "partial")
        selected = summary["selected_sources"]["process"]
        self.assertEqual(selected["evictions_before_save"], 0)
        self.assertEqual(selected["uncertain_membership"], dict(retained=2, omitted=2))
        rows = self.run_op("query", id=recording, limit=1000)["rows"]
        # The live view can refresh between metrics from the same snapshot.
        at_end = sum(m["time_ns"] == end for m in metrics)
        self.assertEqual(len(rows), live["available_rows"] - at_end)
        self.assertTrue(all(start <= row["time_ns"] < end for row in rows))
        checked = self.run_op("query", id=recording, query=dict(interval=[start, end]))["result"]
        self.assertEqual(checked["indeterminate"], 2)
        self.assertEqual(checked["included"], len(rows) - 2)

    def test_rolling_borrowed_target(self):
        plan = dict(pid=os.getpid(), interval_ms=15, duration_ms=3000, rolling={"max_rows": 20})
        handle = self.run_op("record", request="rolling", plan=plan)["id"]
        try:
            self.run_op("query", id=handle, reject=True)
            time.sleep(0.4)
            live = self.run_op("monitor", id=handle)
            self.assertGreater(live["evictions"], 0)
            self.assertEqual(live["sources"]["process"]["available_rows"], live["available_rows"])
            self.assertEqual(live["sources"]["process"]["first_ns"], live["first_ns"])
            self.assertEqual(live["interval_ns"], 15_000_000)
            metrics = list(live["metrics"].values())
            self.assertTrue(metrics)
            self.assertTrue(all(m["receipt_age_ns"] >= 0 for m in metrics))
            save = self.run_op(
                "control",
                id=handle,
                request="save",
                action="save",
                start_ns=0,
                end_ns=live["last_ns"] + 1,
            )
            saved = self.wait(save["id"])["outcome"]
            self.assertEqual(saved["coverage"], "partial")
            self.run_op("control", id=handle, request="kill", action="terminate", reject=True)
        finally:
            self.run_op("control", id=handle, request="stop", action="stop")
            self.wait(handle)
        rows = self.run_op("query", id=saved["recording"])["rows"]
        self.assertGreater(len(rows), 0)
        actual = self.run_op("get", id=saved["recording"])["summary"]["selected_sources"]["process"]
        self.assertEqual(actual["available_rows"], len(rows))
        self.assertEqual(actual["first_ns"], min(row["time_ns"] for row in rows))
        self.assertEqual(actual["last_ns"], max(row["time_ns"] for row in rows))


class Profiles(Client):
    @unittest.skipUnless(shutil.which("go"), "requires Go")
    def test_recursive_cpu_profile_matches_go_without_executable(self):
        guide = self.run_op("sdk", language="go")
        code = (ROOT / "tests/fixtures/recursive.go").read_text()
        for path, text in guide["files"].items():
            (self.root / path).write_text(code if path == "probe.go" else text)
        subprocess.run(guide["build"], cwd=self.root, check=True)
        plan = dict(guide["plan"], cwd=str(self.root))
        starts = self.root / "starts"
        pids = []
        for damage in (False, True):
            plan["env"] = {"DAMAGE_PROFILE": str(int(damage))}
            preview = self.run_op("preview", plan=plan)
            self.assertEqual(starts.exists(), damage)
            rid = self.run_op("record", request=f"run{damage}", plan=plan, preview=preview)["id"]
            item = self.wait(rid)
            self.assertEqual(item["status"], "partial" if damage else "complete", item["summary"])
            execution = item["summary"]["execution"]
            pids.append(str(execution["pid"]))
            self.assertEqual(starts.read_text().splitlines(), pids)
            for source in ("sdk", "process"):
                rows = self.run_op("query", id=rid, source=source)["rows"]
                self.assertTrue(rows)
                self.assertEqual({row["pid"] for row in rows}, {execution["pid"]})
                if source == "sdk":
                    self.assertEqual(rows[0]["value"], int(execution["stdout"]))
            profile = next(a for a in item["originals"] if a["format"] == "pprof")
            if damage:
                self.assertEqual(profile["size"], 10)
                self.assertEqual(profile["interpretation"], "unavailable")
                continue
            file = self.root / "kept.pprof"
            self.run_op("export", id=rid, artifact=profile["id"], path=str(file), request="cpu")
            live = rid

        (self.root / plan["argv"][0]).unlink()
        for path in guide["files"]:
            (self.root / path).unlink()
        captured = self.project
        portable = self.root / "standalone"
        self.project = portable
        self.run_op("init")
        with patch.dict(os.environ, PATH=""):
            again = self.run_op("import", request="only", format="pprof", path=str(file))["id"]
        samples = self.run_op("query", id=again, query=dict(leaf="main.measured"))["rows"]
        self.assertTrue(samples)
        depths = [sum(f["name"] == "main.measured" for f in row["stack"]) for row in samples]
        self.assertEqual(max(depths), 4)
        for row in samples:
            labels = {v["key"]: v["string"] for v in row["labels"]}
            self.assertEqual(labels["phase"], "recursive")
            self.assertEqual([v["type"] for v in row["weights"]], ["samples", "cpu"])
        for measure, units in [("samples/count", "count"), ("cpu/nanoseconds", "ns")]:
            # Disable external symbols. Tied weights share one competition rank.
            top = subprocess.check_output(
                [
                    "go",
                    "tool",
                    "pprof",
                    "-top",
                    "-cum",
                    "-symbolize=none",
                    "-nodecount=0",
                    "-nodefraction=0",
                    "-sample_index=" + measure.split("/")[0],
                    "-unit=" + units,
                    str(file),
                ],
                text=True,
            )
            values = []
            for line in top.splitlines():
                fields = line.split()
                if len(fields) >= 6 and fields[1].endswith("%") and fields[4].endswith("%"):
                    values.append(
                        (
                            fields[5],
                            int(fields[0].removesuffix("ns")),
                            int(fields[3].removesuffix("ns")),
                        )
                    )
            _, flat, cum = next(v for v in values if v[0] == "main.measured")
            self.assertGreater(flat, 0)
            rank = 1 + sum(v[2] > cum for v in values)
            for recording, source in [(live, "go.cpu"), (again, None)]:
                self.project = captured if source else portable
                args = dict(id=recording, query=dict(op="ranking", measure=measure), limit=1000)
                if source:
                    args["source"] = source
                with patch.dict(os.environ, PATH=""):
                    report = self.run_op("query", **args)
                rows = report["rows"]
                [known] = [r for r in rows if r["frame"]["name"] == "main.measured"]
                self.assertEqual((known["self"], known["inclusive"]), (flat, cum))
                self.assertEqual(1 + sum(r["inclusive"] > cum for r in rows), rank)
                self.assertEqual(report["result"]["total"], sum(v[1] for v in values))
        self.assertEqual(starts.read_text().splitlines(), pids)

    @unittest.skipUnless(shutil.which("go"), "requires Go")
    def test_three_contributions(self):
        guide = self.run_op("sdk", language="go")
        for path, content in guide["files"].items():
            (self.root / path).write_text(content)
        subprocess.run(guide["build"], cwd=self.root, check=True)
        plan = dict(guide["plan"], cwd=str(self.root))
        rec = self.run_op("record", request="one", plan=plan)["id"]
        result = self.wait(rec)
        self.assertEqual(result["status"], "complete", result)
        self.assertEqual(
            {check["name"]: check["passed"] for check in result["summary"]["checks"]},
            {"stdout": True, "sdk.checksum": True, "exit_code": True},
        )
        self.assertGreater(self.run_op("query", id=rec, source="process")["result"]["included"], 0)
        events = self.run_op("query", id=rec, source="sdk")["rows"]
        self.assertEqual([e["value"] for e in events if e["name"] == "checksum"], [1777])
        file = self.root / "original.pprof"
        original = result["originals"][0]
        self.run_op("export", id=rec, artifact=original["id"], path=str(file), request="export")
        self.assertEqual(hashlib.sha256(file.read_bytes()).hexdigest(), original["sha256"])
        imported = self.run_op("import", path=str(file), format="pprof", request="again")["id"]
        for unit in ["samples/count", "cpu/nanoseconds"]:
            query = dict(op="ranking", measure=unit)
            a = self.run_op("query", id=rec, source="go.cpu", query=query)
            b = self.run_op("query", id=imported, query=query)
            self.assertGreater(a["result"]["total"], 0)
            self.assertEqual(a["result"]["total"], b["result"]["total"])
            self.assertIn("measuredLoop", json.dumps(a["rows"]))
        top = subprocess.check_output(["go", "tool", "pprof", "-top", str(file)], text=True)
        self.assertIn("measuredLoop", top)


if __name__ == "__main__":
    unittest.main()
