"""Pinned premises, competing interpretations and scoped workspace refresh."""

import json
import os
import unittest
from unittest.mock import patch

from workspace import Client


class Knowledge(Client):
    def contribute(self, request, category, title, *links, **fields):
        return self.run_op(
            "knowledge",
            request=request,
            category=category,
            title=title,
            links=list(links),
            **fields,
        )

    def edit(self, old, request, reason, **fields):
        return self.run_op(
            "knowledge",
            request=request,
            id=old["id"],
            expected_version=old["version"],
            reason=reason,
            **fields,
        )

    def review(self, item):
        return self.run_op("get", id=item["id"])["review"]["issues"]

    def test_reevaluation_preserves_named_inputs_and_previous_answer(self):
        def sample(value, build):
            return dict(value=value, unit="ns", stack=[{"name": "work", "id": 1, "build": build}])

        first = self.run_op("contribute", request="first", source="clock", close=False,
                            rows=[sample(3, "a")])
        saved = self.run_op("save", request="save", id=first["id"], revision=first["revision"],
                            title="baseline", query={"op":"ranking"})
        baseline = self.run_op("get", id=saved["id"])
        self.assertTrue(baseline["result"]["provisional"])
        same = self.run_op("reevaluate", id=saved["id"])["changes"]
        self.assertEqual(same["inputs"]["added"], 0)
        self.assertFalse(same["output"]["changed"])
        self.run_op("contribute", request="second", source="clock", id=first["id"],
                    rows=[sample(5, "b")], close=False)
        state = self.run_op("status")
        review = self.run_op("reevaluate", id=saved["id"])
        self.assertEqual(state, self.run_op("status"))
        change = review["changes"]
        self.assertEqual(change["previous_view"], first["revision"])
        self.assertEqual(change["inputs"]["added"], 1)
        self.assertEqual(change["inputs"]["removed"], 0)
        self.assertFalse(change["method_changed"])
        self.assertEqual(change["frame_mappings"], "changed")
        self.assertTrue(change["output"]["changed"])
        self.assertEqual(review["answer"]["result"]["total"], 8)
        self.run_op("contribute", request="third", source="clock", id=first["id"],
                    rows=[sample(12, "c")])
        write = dict(request="update", id=saved["id"], revision=review["revision"], title="later")
        updated = self.run_op("save_reevaluation", **write)
        self.assertEqual(updated, self.run_op("save_reevaluation", **write))
        self.assertEqual(baseline, self.run_op("get", id=saved["id"], revision=saved["revision"]))
        current = self.run_op("get", id=saved["id"])
        self.assertEqual(current["result"], baseline["result"])
        self.assertIn("changed premise", [issue["issue"] for issue in current["review"]["issues"]])
        later = self.run_op("get", id=updated["id"])
        self.assertEqual(later["previous"], saved["id"])
        self.assertEqual(later["recordings"], [first["id"]])
        self.assertEqual(later["result"]["changes"], change)
        self.assertEqual(later["result"]["result"]["total"], 8)
        newest = self.run_op("reevaluate", id=updated["id"], query={"op":"paths"})
        self.assertTrue(newest["changes"]["method_changed"])
        self.assertTrue(newest["changes"]["source_outcomes_changed"])
        self.assertEqual(newest["answer"]["result"]["total"], 20)
        policy = self.root / "policy.json"
        approved = {saved["id"]: True, updated["id"]: True, first["id"]: True}
        policy.write_text(json.dumps(dict(project=self.identity, items=approved)))
        with patch.dict(os.environ, HUNIN_SCOPE_FILE=str(policy)):
            self.run_op("reevaluate", id=updated["id"])
            del approved[saved["id"]]
            policy.write_text(json.dumps(dict(project=self.identity, items=approved)))
            self.run_op("reevaluate", id=updated["id"], reject=True)

    def test_purpose_and_linked_premises_change_relevance(self):
        facts = dict(operation="decode", caller="task", input="same", links=["job"],
                     population="all", work="one block", implementation="decoder-v1",
                     dependencies=["zlib-v1"], environment="release", device="m4",
                     preparation="warm", clock="monotonic", mode="standalone")
        claim = self.contribute("c", "context", "isolated decode", dependencies=facts)
        use = dict(id=claim["id"], target="editor", current=dict(facts, caller="idle"))
        cost = self.run_op("relevance", purpose="transfer_cost", **use)
        self.assertEqual(cost["assessment"],"supported")
        self.assertIn("caller",[entry["key"] for entry in cost["outside_rule"]])
        occurrence = self.run_op("relevance", purpose="occurrence", **use)
        self.assertEqual(occurrence["assessment"],"changed")
        self.assertEqual(occurrence["changed"][0]["key"],"caller")
        locate = self.run_op("relevance",purpose="locate_code", **use)
        self.assertEqual(locate["assessment"],"inconclusive")
        self.assertIn("image_sha256",locate["missing"])
        missing = self.run_op("relevance",purpose="transfer_cost", required=["driver"], **use)
        self.assertEqual(missing["missing"],["driver"])
        use["current"]["check"] = "failed"
        self.assertEqual(self.run_op("relevance",purpose="transfer_cost",**use)["assessment"],
                         "inconclusive")
        rule = dict(constraint="fast",consumer="user",output="decoded rgba")
        decision = self.contribute("d","decision","ship decoder",claim["id"],dependencies=rule)
        assessment = dict(id=decision["id"],purpose="reuse_decision",target="editor",current=rule)
        self.assertEqual(self.run_op("relevance", **assessment)["assessment"],"inconclusive")
        assessment["premises"] = {claim["id"]: facts}
        self.assertEqual(self.run_op("relevance", **assessment)["assessment"],"supported")
        facts["implementation"] = "decoder-v2"
        changed = self.run_op("relevance", **assessment)
        self.assertEqual(changed["assessment"],"inconclusive")
        cause = changed["review"]["premises"][0]
        self.assertEqual(cause["id"],claim["id"])
        self.assertEqual(cause["facts"]["changed"][0]["key"],"implementation")

    def test_fresh_driver_rule_preserves_the_saved_ratio(self):
        def arm(name,size):
            record = self.run_op("contribute", request=name, source="observer",
                                 rows=[dict(value=size,unit="bytes")])
            choice = self.run_op("save",request="save-"+name,id=record["id"],title=name,
                                 revision=record["revision"],query=dict(op="total"))
            return [dict(selection=choice["id"])]
        compare = dict(a=arm("A",4096), b=arm("B",1024), method={})
        saved = self.run_op("save_comparison", request="ratio", **compare, title="bytes",
                            revision=self.run_op("status")["revision"],
                            dependencies=dict(input="block",driver="v1"))
        original = self.run_op("get",id=saved["id"])
        self.assertEqual(original["result"]["ratio"],0.25)
        use = dict(id=saved["id"], purpose="selected controls", target="release",
                   current=dict(input="block",driver="v1"),required=["input"])
        baseline = self.run_op("relevance",**use)
        self.assertEqual(baseline["matched"],["input"])
        use["required"].append("driver")
        control = self.run_op("relevance",**use)
        self.assertEqual(control["matched"],["driver","input"])
        use["current"]["driver"] = "v2"
        assessment = self.run_op("relevance",**use)
        self.assertEqual(assessment["assessment"],"changed")
        self.assertEqual(assessment["changed"],[dict(key="driver",before="v1",after="v2")])
        self.assertEqual(self.run_op("get", id=saved["id"]),original)
        self.assertEqual(self.run_op("status")["revision"],saved["revision"])

    def test_corrections_leave_historical_views_and_decisions_intact(self):
        record = self.run_op("contribute", request="r", source="lab", rows=[{"value": 11}])
        answer = self.run_op(
            "save",
            request="s",
            id=record["id"],
            title="median",
            query={},
            revision=record["revision"],
        )
        unverified = self.contribute("h", "finding", "probably the parser")
        self.assertEqual(unverified["category"], "hypothesis")
        finding = self.contribute("f", "finding", "delay in the parser", answer["id"], author="lab")
        decision = self.contribute(
            "d", "decision", "keep the old parser", finding["id"], notes="pending a second sample"
        )
        original = self.run_op("get", id=decision["id"])
        self.assertEqual(original["versions"], {finding["id"]: finding["version"]})
        self.assertIn("missing checks", [issue["issue"] for issue in self.review(decision)])
        investigation = self.run_op(
            "investigate", request="q", title="which parser?", links=[finding["id"]]
        )
        new = self.edit(finding, "f2", "wrong stage", title="delay in the queue", state="corrected")
        error = self.edit(finding, "f3", "retry", title="concurrent proposal", reject=True)
        self.assertIn("delay in the queue", error)
        self.assertIn("concurrent proposal", error)
        self.run_op(
            "investigate",
            request="q2",
            id=investigation["id"],
            title="which parser?",
            expected_version=investigation["version"],
            notes="review pending",
        )
        self.assertEqual(
            self.run_op("get", id=investigation["id"])["versions"], original["versions"]
        )
        self.edit(new, "f4", "insufficient coverage", state="withdrawn")
        latest = self.run_op("get", id=decision["id"])
        self.assertEqual(latest["version"], original["version"])
        self.assertEqual(latest["versions"], original["versions"])
        self.assertEqual(
            self.run_op("get", id=decision["id"], revision=decision["revision"]), original
        )
        self.assertTrue(
            {"changed premise", "withdrawn"}.issubset({i["issue"] for i in self.review(decision)})
        )
        history = self.run_op("history", id=finding["id"])["items"]
        self.assertEqual([v["author"] for v in history], [None, None, "lab"])
        self.assertFalse(history[-1]["author_verified"])
        related = self.run_op("related", id=finding["id"])
        incoming = {
            r["item"]["id"]: r["cited_version"]
            for r in related["items"]
            if r["direction"] == "incoming"
        }
        self.assertEqual(
            incoming, {decision["id"]: finding["version"], investigation["id"]: finding["version"]}
        )
        self.assertEqual(len(self.run_op("get", id=answer["id"])["result"]["rows"]), 1)
        self.contribute(
            "bad",
            "decision",
            "invalid pin",
            finding["id"],
            versions={finding["id"]: decision["revision"]},
            reject=True,
        )
        self.assertEqual(
            self.run_op("status", search="which parser")["investigations"][0]["id"],
            investigation["id"],
        )

    def test_open_disagreements_and_withdrawals_block_current_endorsement(self):
        premise = self.contribute("p", "requirement", "must finish in 1 second")
        substitute = self.contribute("a", "requirement", "2 seconds for batch work")
        decision = self.contribute(
            "d", "decision", "use the fast path", premise["id"], dependencies={"batch": False}
        )
        use = dict(
            id=decision["id"], purpose="reuse", target="interactive", current={"batch": False}
        )
        self.assertEqual(self.run_op("relevance", **use)["assessment"], "supported")
        conflict = self.contribute(
            "x", "disagreement", "batch or interactive?", premise["id"], substitute["id"]
        )
        report = self.run_op("relevance", **use)
        self.assertEqual(report["assessment"], "inconclusive")
        self.assertIn("disagreement", [i["issue"] for i in report["review"]["issues"]])
        self.assertEqual(
            self.run_op("relevance", **{**use, "current": {"batch": True}})["assessment"], "changed"
        )
        self.edit(
            conflict,
            "bad",
            "invalid choice",
            state="resolved",
            resolution=[decision["id"]],
            reject=True,
        )
        self.edit(
            conflict,
            "resolution",
            "confirmed interactive",
            state="resolved",
            resolution=[premise["id"], substitute["id"]],
        )
        self.assertEqual(self.run_op("relevance", **use)["assessment"], "supported")
        self.edit(premise, "withdraw", "new latency budget", state="withdrawn")
        self.assertEqual(self.run_op("relevance", **use)["assessment"], "inconclusive")

    def test_refresh_pins_order_across_late_publications(self):
        first = self.run_op(
            "contribute", request="r", source="queue", close=False, rows=[{"time_ns": 90}]
        )
        record = first["id"]
        question = self.run_op("investigate", request="q", title="which job?", links=[record])
        last = self.run_op(
            "contribute",
            request="s",
            source="queue",
            id=record,
            rows=[{"time_ns": 5}, {"time_ns": 4}],
        )
        args = {"from": first["revision"]}
        whole = self.run_op("changes", **args)
        page = self.run_op("changes", limit=1, **args)
        self.run_op(
            "investigate",
            request="u",
            title="which job?",
            links=[],
            id=question["id"],
            expected_version=question["version"],
        )
        self.run_op("changes", reject=True, id=record, cursor=page["cursor"], **args)
        self.run_op("changes", reject=True, **{"from": "unknown"})
        collected = []
        while True:
            self.assertEqual(page["revision"], last["revision"])
            collected.extend(page["items"])
            if not page["cursor"]:
                break
            page = self.run_op("changes", limit=1, cursor=page["cursor"], **args)
        self.assertEqual(collected, whole["items"])
        self.assertEqual(
            [change["kind"] for change in collected],
            ["investigation", "recording", "observation", "observation"],
        )
        self.assertEqual([change["time_ns"] for change in collected[2:]], [5, 4])
        self.assertEqual(collected[1]["status"], "complete")
        self.assertEqual(
            self.run_op("changes", **{"from": last["revision"]})["items"][0]["links"], []
        )
        self.assertEqual(self.run_op("changes", revision=first["revision"], **args)["items"], [])

    def test_restricted_refresh_and_relevance_do_not_expose_hidden_contradictions(self):
        policy = self.root / "policy.json"
        premise = self.contribute("p", "requirement", "visible premise")
        decision = self.contribute(
            "d", "decision", "visible judgment", premise["id"], dependencies={"batch": False}
        )
        recording = self.run_op(
            "contribute", request="q", source="queue", rows=[{"time_ns": 510}, {"time_ns": 999}]
        )
        grants = {
            premise["id"]: True,
            decision["id"]: True,
            recording["id"]: {"sources": {"queue": ["value"]}},
        }
        policy.write_text(json.dumps({"project": self.identity, "items": grants}))
        limited = {"HUNIN_SCOPE_FILE": str(policy)}
        use = dict(
            id=decision["id"], purpose="reuse", target="interactive", current={"batch": False}
        )
        args = {"from": premise["revision"]}
        with patch.dict(os.environ, limited):
            before = self.run_op("relevance", **use)
            self.assertEqual(before["assessment"], "inconclusive")
            changes = self.run_op("changes", **args)
            self.assertEqual(
                [item["kind"] for item in changes["items"]],
                ["knowledge", "observation", "observation"],
            )
            self.assertNotIn("time_ns", str(changes))
            cursor = self.run_op("changes", limit=1, **args)["cursor"]
        hidden = self.contribute("x", "disagreement", "hidden premise", premise["id"])
        with patch.dict(os.environ, limited):
            after = self.run_op("relevance", **use)
            for result in [before, after]:
                result.pop("revision")
            self.assertEqual(before, after)
            self.assertEqual(self.run_op("status", search="hidden premise")["total"], 0)
            self.assertEqual(self.run_op("changes", **args)["items"], changes["items"])
            self.assertNotIn(hidden["id"], str(self.run_op("related", id=premise["id"])))
            self.run_op("related", id=hidden["id"], reject=True)
            grants.pop(decision["id"])
            policy.write_text(json.dumps({"project": self.identity, "items": grants}))
            self.run_op("changes", cursor=cursor, reject=True, **args)

    def test_citations_require_access_to_the_original_premise(self):
        private = self.contribute("private", "context", "internal build")
        old = self.contribute("subject", "requirement", "budget", private["id"])
        decision = self.contribute("choice", "decision", "confidential choice", old["id"])
        new = self.edit(old, "revision", "applies to all builds", links=[])
        self.edit(private, "withdraw", "wrong build", state="withdrawn")
        self.assertIn("withdrawn", [issue["issue"] for issue in self.review(decision)])
        policy = self.root / "policy.json"
        grants = {old["id"]: True, decision["id"]: True}
        policy.write_text(json.dumps({"project": self.identity, "items": grants}))
        with patch.dict(os.environ, {"HUNIN_SCOPE_FILE": str(policy)}):
            self.assertEqual(self.run_op("get", id=old["id"])["version"], new["version"])
            self.run_op("get", id=old["id"], revision=old["version"], reject=True)
            self.run_op("get", id=decision["id"], reject=True)
            self.assertEqual(self.run_op("related", id=old["id"])["items"], [])
            self.assertEqual(self.run_op("status", search="confidential")["total"], 0)
            changes = self.run_op("changes", **{"from": private["version"]})
            self.assertEqual([change["version"] for change in changes["items"]], [new["version"]])
            grants[private["id"]] = True
            policy.write_text(json.dumps({"project": self.identity, "items": grants}))
            self.assertEqual(
                self.run_op("get", id=decision["id"])["versions"][old["id"]], old["version"]
            )

    def test_removals_are_bounded_by_revision_and_visibility(self):
        source = self.run_op("contribute", request="r", source="lab", rows=[{"value": 11}])
        rid = source["id"]
        finding = self.contribute("finding", "finding", "private finding", rid)
        args = {"from": finding["revision"]}
        other = self.contribute("other", "question", "unrelated")
        first = self.run_op("changes", limit=1, **args)
        preview = self.run_op("remove_preview", id=rid)
        removed = self.run_op("remove", id=rid, request="private-delete", preview=preview)
        event = dict(kind="removal", id=rid, status="removed", revision=removed["revision"])
        full = dict(event, affected=[finding["id"]])
        self.assertEqual(self.run_op("changes", **args)["items"], first["items"] + [full])
        self.assertEqual(self.run_op("changes", **args, revision=other["revision"]), first)
        self.assertEqual(self.run_op("changes", **args, id=rid)["items"], [full])
        self.assertEqual(self.run_op("changes", **{"from": removed["revision"]})["items"], [])
        page = self.run_op("changes", limit=1, **args)
        self.contribute("later", "question", "after the page")
        tail = self.run_op("changes", cursor=page["cursor"], **args)
        self.assertEqual(tail["items"], [full])
        policy = self.root / "scope.json"
        with patch.dict(os.environ, {"HUNIN_SCOPE_FILE": str(policy)}):
            policy.write_text(json.dumps({"project": self.identity, "items": {rid: True}}))
            self.assertEqual(self.run_op("changes", **args)["items"], [event])
            self.assertEqual(self.run_op("changes", **args, id=rid)["items"], [event])
            policy.write_text(json.dumps({"project": self.identity, "items": {}}))
            self.assertEqual(self.run_op("changes", **args)["total"], 0)
            self.run_op("changes", **args, id=rid, reject=True)


if __name__ == "__main__":
    unittest.main()
