"""Completeness claims and late evidence at pinned project revisions."""

import json
import os
import sqlite3
import subprocess
import time
import unittest
from unittest.mock import patch

from workspace import BIN, Client


class Delivery(Client):
    signal = dict(name="request", target="worker", clock="local")
    event = dict(**signal, time_ns=15, event_id="a", value=3)

    def record(self, request, **fields):
        return self.run_op(
            "contribute",
            request=request,
            source="producer",
            generation="run",
            delivery="end",
            sequence=0,
            rows=[dict(self.event, **fields)],
            completion=dict(
                **self.signal,
                start_ns=10,
                end_ns=20,
                batches=1,
                method="exact",
                collection="complete",
            ),
        )["id"]

    def count(self, recording, **args):
        return self.run_op(
            "query", id=recording, query=dict(op="exact_count", completion="end"), **args
        )

    def test_event_distributions_and_pins_keep_producer_local_ids(self):
        def send(request, rows, **kwargs):
            return self.run_op(
                "contribute",
                request=request,
                delivery=request,
                source="measure",
                generation="run",
                rows=rows,
                **kwargs,
            )["id"]

        def sample(local, value, producer=7):
            return dict(event_id=local, producer=producer, value=value, unit="ns")

        a, b, c = sample("one", 2), sample("two", 30), sample("three", 4)
        first = send("first", [a, b], close=False)
        send("second", [b, c], id=first, close=False)
        q = dict(op="distribution", percentiles=[60])

        def stats(population, **extra):
            result = self.run_op(
                "query",
                id=first,
                query=dict(q, population=population),
                **extra,
            )["rows"][0]
            return result["sum"], result["mean"], result["median"], result["percentiles"]["60"]

        self.assertEqual(stats("events"), (36, 12, 4, 4))
        self.assertEqual(stats("rows"), (66, 16.5, 17, 30))
        send("writer", [sample("two", 10, "7")], id=first, close=False)
        view = self.run_op("query", id=first, query=q)["revision"]
        saved = self.run_op(
            "save", id=first, query=q, revision=view, title="before dispute", request="pin"
        )
        before = self.run_op("get", id=saved["id"])["result"]
        self.assertEqual(before["rows"][0]["sum"], 46)
        inputs = before["result"]["inputs"]
        twos = [r for r in inputs if r["event_id"] == "two"]
        self.assertEqual([r["producer"] for r in twos], [7, 7, "7"])
        self.assertEqual(twos[0]["_origin"], twos[1]["_origin"])
        self.assertNotEqual(twos[0]["_origin"], twos[2]["_origin"])
        self.assertEqual(len({r["_delivery"] for r in twos}), 3)
        send("dispute", [sample("two", 71)], id=first)
        self.assertEqual(self.run_op("query", id=first, query=q)["rows"], [])
        unaffected = self.run_op("query", id=first, query=dict(q, where=dict(producer="7")))
        self.assertEqual(unaffected["rows"][0]["sum"], 10)
        self.assertEqual(self.run_op("get", id=saved["id"])["result"], before)

    def test_inspect_and_import_share_producer_scoping(self):
        path = self.root / "stream.json"
        row = dict(scope="browser_document", event_id=1, value=3)
        rows = [dict(row, context="a"), dict(row, context="b"), dict(row, context="a")]
        path.write_text(json.dumps(rows))
        data = dict(format="json", path=str(path))
        q = dict(op="total")
        self.assertEqual(self.run_op("inspect", **data, query=q)["result"]["rows"][0]["value"], 6)
        recording = self.run_op("import", **data, request="keep")["id"]
        self.assertEqual(self.run_op("query", id=recording, query=q)["rows"][0]["value"], 6)
        refs = self.run_op("query", id=recording, query=dict(op="references"))["rows"]
        self.assertEqual([r["context"] for r in refs], ["a", "b", "a"])
        self.assertEqual([r["scope"] for r in refs], ["browser_document"] * 3)
        self.assertEqual(refs[0]["_origin"], refs[2]["_origin"])
        self.assertNotEqual(refs[0]["_origin"], refs[1]["_origin"])
        self.run_op(
            "contribute",
            source="external",
            request="empty-id",
            rows=[dict(self.event, event_id="")],
            reject=True,
        )
        for n, invalid in enumerate(["", {}, [], True, -1, 3.5]):
            self.run_op(
                "contribute",
                source="external",
                request=f"bad-{n}",
                rows=[dict(self.event, producer=invalid)],
                reject=True,
            )

    def test_only_one_side_of_shared_session_has_an_event_id(self):
        anonymous = dict(value=30, unit="ns", producer=7, session="shared")
        known = dict(anonymous, event_id="two")
        one, two = [
            self.run_op("contribute", request=key, source="measure", rows=[row])["id"]
            for key, row in [("one", anonymous), ("two", known)]
        ]
        for left, right in [(one, two), (two, one)]:
            q = dict(op="distribution")
            evidence = dict(id=left, also=[right])
            merged = self.run_op("query", **evidence, query=q)
            self.assertEqual(merged["rows"], [])
            [conflict] = merged["result"]["conflicts"]
            self.assertEqual(conflict["reason"], "uncertain overlap")
            self.assertEqual(conflict["row"]["_recording"], two)
            self.assertEqual(conflict["other"]["_recording"], one)
            reported = self.run_op("query", **evidence, query=dict(q, population="rows"))
            self.assertEqual(reported["rows"][0]["sum"], 60)

    def test_contradictory_collection(self):
        for i, field in enumerate(
            [
                dict(method="sampled"),
                dict(coverage="partial"),
                dict(coverage="unknown"),
                dict(collection="partial"),
                dict(clock=[]),
            ]
        ):
            with self.subTest(field=field):
                answer = self.count(self.record(f"claim-{i}", **field))
                self.assertFalse(answer["result"]["exact"])
                self.assertEqual(answer["rows"], [])

    def test_late_evidence_suspends_only_affected_counts(self):
        for i, change in enumerate([dict(value=4), dict(event_id="new"), dict(time_ns=20)]):
            with self.subTest(change=change):
                recording = self.record(f"first-{i}")
                late = dict(source="producer", generation="run", late_for=recording)
                self.run_op(
                    "contribute",
                    request=f"unrelated-{i}",
                    rows=[self.event, dict(self.event, event_id="other", time_ns=20)],
                    **late,
                )
                before = self.count(recording)
                self.assertEqual(before["rows"], [{"count": 1}])
                self.run_op(
                    "contribute",
                    request=f"changed-{i}",
                    rows=[dict(self.event, **change)],
                    **late,
                )
                after = self.count(recording)
                self.assertFalse(after["result"]["exact"])
                self.assertEqual(after["rows"], [])
                self.assertEqual(before, self.count(recording, revision=before["revision"]))

    def test_publisher_is_limited_to_one_existing_source_generation(self):
        source = dict(source="producer", generation="run")

        def open_stream(request):
            return self.run_op("contribute", request=request, rows=[], close=False, **source)["id"]

        stream, other = open_stream("start"), open_stream("unrelated")
        grant = dict(id=stream, **source)
        policy = self.root / "publish.json"

        def permit(**extra):
            policy.write_text(json.dumps(dict(project=self.identity, publish=dict(grant, **extra))))

        permit()
        message = dict(
            **grant, request="push", delivery="one", sequence=0, close=False, rows=[self.event]
        )
        done = dict(
            **self.signal, start_ns=10, end_ns=20, batches=1, method="exact", collection="complete"
        )
        with patch.dict(os.environ, {"HUNIN_SCOPE_FILE": str(policy)}):
            catalog = json.loads(subprocess.check_output([str(BIN), "help", "--json"]))
            self.assertEqual([entry["name"] for entry in catalog], ["contribute"])
            schema = catalog[0]["inputSchema"]
            self.assertIn("generation", schema["required"])
            self.assertIn("close", schema["required"])
            self.assertNotIn("completion", schema["properties"])
            self.run_op("status", reject=True)
            self.run_op("get", id=stream, reject=True)
            self.run_op("query", id=other, reject=True)
            self.run_op("control", id=stream, action="stop", request="stop", reject=True)
            self.run_op("quota", quota_bytes=1, request="quota", reject=True)
            self.run_op("contribute", request="new", close=False, rows=[], reject=True, **source)
            self.run_op("contribute", request="close", rows=[], reject=True, **grant)
            for change in [
                dict(id=other),
                dict(source="other"),
                dict(generation="prior"),
                dict(close=True),
                dict(completion=done),
                dict(late_for=other),
            ]:
                self.run_op("contribute", reject=True, **dict(message, **change))
            receipt = self.run_op("contribute", **message)
            self.assertEqual(self.run_op("contribute", **message), receipt)
            self.run_op("contribute", reject=True, **dict(message, rows=[]))
            policy.write_text(json.dumps(dict(project=self.identity, items={})))
            self.run_op("contribute", reject=True, **message)
            permit(completion=True, close=True)
            self.run_op("contribute", request="end", rows=[], completion=done, **grant)
            retry = self.run_op("contribute", **dict(message, request="retry"))
            self.assertEqual(retry["delivery"], receipt["delivery"])
            self.run_op("contribute", reject=True, **dict(message, request="late", delivery="two"))
        self.assertEqual(self.count(stream)["rows"], [{"count": 1}])
        self.assertEqual(self.run_op("query", id=other)["rows"], [])

    def test_publisher_revoked_while_waiting_for_a_writer(self):
        stream = self.run_op(
            "contribute", source="producer", request="start", rows=[], close=False
        )["id"]
        grant = dict(id=stream, generation=stream, source="producer")
        policy = self.root / "publish.json"
        policy.write_text(json.dumps(dict(project=self.identity, publish=grant)))
        db = sqlite3.connect(self.project / "project.sqlite")
        self.addCleanup(db.close)
        db.execute("BEGIN IMMEDIATE")
        with subprocess.Popen(
            [str(BIN), "--project", str(self.project), "--json", "contribute", "-"],
            env=dict(os.environ, HUNIN_SCOPE_FILE=str(policy)),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        ) as pending:
            pending.stdin.write(
                json.dumps(dict(request="blocked", rows=[self.event], close=False, **grant))
            )
            pending.stdin.close()
            time.sleep(0.15)
            self.assertIsNone(pending.poll())
            policy.write_text(json.dumps(dict(project=self.identity, items={})))
            db.rollback()
            self.assertNotEqual(pending.wait(timeout=10), 0)
        self.assertEqual(self.run_op("query", id=stream)["rows"], [])


if __name__ == "__main__":
    unittest.main()
