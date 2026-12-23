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
