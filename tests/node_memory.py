"""Inspect observed V8 fields on one or two directly selected Node builds."""

import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import sys
import unittest
from unittest.mock import patch

from workspace import Client


@unittest.skipUnless(shutil.which("node"), "Node required")
class NodeMemory(Client):
    def setUp(self):
        super().setUp()
        self.script = self.root / "work.cjs"
        self.script.write_text("""
const fs = require('node:fs');
const read = require('node:v8').getHeapStatistics;
const before = read();
process.once('beforeExit', () => setTimeout(() => {
  global.keep = Array.from({length:50000},(_,i)=>({i}));
  fs.appendFileSync('witness', JSON.stringify({
    before, after:read(), node:process.version, v8:process.versions.v8,
    after_ms:require('node:perf_hooks').performance.now()
  })+'\\n');
}, 90));
""")
        self.witness = self.root / "witness"

    def record(self, node, label, fields=None, optional=False, failed=False):
        plan = dict(
            mode="prepared",
            argv=[str(node), str(self.script)],
            cwd=str(self.root),
            inputs=[str(self.script)],
            interval_ms=20,
            preparation_ms=30000,
            sources=["process", dict(id="node.memory", optional=optional)],
        )
        if fields is not None:
            plan["node_heap_fields"] = fields
        preview = self.run_op("preview", plan=plan)
        self.assertTrue(preview["admissible"])
        self.assertFalse(self.witness.exists())
        rid = self.run_op("record", request=label, plan=plan, preview=preview)["id"]
        result = self.run_op("wait", id=rid, timeout_ms=30000, expected_exit=int(failed))
        self.assertEqual(result["summary"]["execution"]["released"], not failed, result)
        helper = result["summary"]["sources"][1]
        if failed:
            self.assertFalse(self.witness.exists())
            return
        self.assertEqual(result["status"], "complete", result)
        witness = json.loads(self.witness.read_text())
        self.witness.unlink()
        if optional:
            self.assertEqual(helper["status"], "unavailable")
            self.assertIn(fields[0], helper["reason"])
            return
        observed = self.discover(rid)
        self.assertEqual(observed["recording"], rid)
        self.assertEqual(
            observed["program"]["sha256"], hashlib.sha256(node.read_bytes()).hexdigest()
        )
        inventory = observed["inventory"]
        self.assertEqual(inventory, helper["node_heap_inventory"])
        self.assertEqual(inventory["node"], witness["node"])
        self.assertEqual(inventory["v8"], witness["v8"])
        names = {f["name"] for f in inventory["fields"]}
        self.assertEqual(names, set(witness["before"]))
        self.assertEqual(inventory["selected"], fields or ["used_heap_size"])
        query = dict(id=rid, source="node.memory", limit=1000)
        rows = self.run_op("query", **query)["rows"]
        samples = [r for r in rows if "native_field" in r]
        self.assertEqual({r["name"] for r in samples}, set(inventory["selected"]))
        self.assertGreaterEqual(samples[-1]["begin_source_ms"], witness["after_ms"])
        original = next(a for a in result["originals"] if a["format"] == "jsonl")
        path = self.root / (label + ".jsonl")
        self.run_op(
            "export", id=rid, artifact=original["id"], path=str(path), request="out-" + label
        )
        self.assertEqual(original["sha256"], hashlib.sha256(path.read_bytes()).hexdigest())
        raw = [json.loads(line) for line in path.read_text().splitlines()]
        self.assertEqual(raw[0]["inventory"], inventory)
        self.assertEqual(
            [r["value"] for r in samples], [r["value"] for r in raw if "native_field" in r]
        )
        if not fields:
            self.assertEqual(set(samples[0]["stats"]), names)
        else:
            self.assertTrue(all("stats" not in r for r in samples))
        if fields and "total_allocated_bytes" in fields:
            key = "total_allocated_bytes"
            counters = [r for r in samples if r["name"] == key]
            self.assertTrue(
                all(r["quantity"] == "cumulative" and r["unit"] == "bytes" for r in counters)
            )
            self.assertLessEqual(counters[0]["value"], witness["before"][key])
            self.assertLess(witness["before"][key], witness["after"][key])
            self.assertLessEqual(witness["after"][key], counters[-1]["value"])
            self.run_op("query", **query, query=dict(op="total", where=dict(name=key)), reject=True)
        return names, rid

    def discover(self, rid):
        data = self.run_op("discover", source="node.memory", node_heap_recording=rid)
        self.assertFalse(self.witness.exists())
        return data["sources"][0]["heap_fields"]["observed"]

    def test_fields_and_preparation(self):
        node = Path(shutil.which("node")).resolve()
        self.record(node, "observed", ["used_heap_size", "number_of_native_contexts"])
        # Avoid rehashing a large runtime in each invalid preview.
        if os.name == "posix":
            wrapper = self.root / "node"
            wrapper.write_text(f'#!/bin/sh\nexec {shlex.quote(str(node))} "$@"\n')
            wrapper.chmod(0o700)
            node = wrapper
        self.record(node, "missing", ["absent_heap_field"], failed=True)
        self.record(node, "optional", ["absent_heap_field"], optional=True)
        for fields in ([], ["a", "a"], ["a\nb"], ["*"], [None]):
            self.run_op(
                "preview",
                reject=True,
                plan=dict(
                    mode="prepared",
                    argv=[str(node)],
                    sources=["node.memory"],
                    node_heap_fields=fields,
                ),
            )

    @unittest.skipUnless(os.environ.get("HUNIN_NODE_HEAP_BUILDS"), "set two ordered Node paths")
    def test_build_delta(self):
        old, new = [
            Path(p).resolve() for p in os.environ["HUNIN_NODE_HEAP_BUILDS"].split(os.pathsep)
        ]
        before, old_id = self.record(old, "older")
        after, new_id = self.record(new, "newer")
        extra = "total_allocated_bytes"
        self.assertIn(extra, after - before)
        self.record(old, "absent", [extra], failed=True)
        self.record(new, "counter", [extra])
        history = self.discover(new_id)
        if sys.platform == "darwin":
            # Expose an unrelated real profiler only on this subprocess search path.
            tools = self.root / "tools"
            tools.mkdir()
            with patch.dict(os.environ, PATH=str(tools)):
                prior = self.run_op("discover")["sources"]
                self.assertIsNone(shutil.which("sample"))
                (tools / "sample").symlink_to("/usr/bin/sample")
                self.assertIsNotNone(shutil.which("sample"))
                self.assertEqual(self.run_op("discover")["sources"], prior)
                self.assertEqual(self.discover(new_id), history)
        self.assertNotIn(extra, {f["name"] for f in self.discover(old_id)["inventory"]["fields"]})


if __name__ == "__main__":
    unittest.main()
