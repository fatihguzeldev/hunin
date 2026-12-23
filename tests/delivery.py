"""Completeness claims and late evidence at pinned project revisions."""

import unittest

from workspace import Client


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


if __name__ == "__main__":
    unittest.main()
