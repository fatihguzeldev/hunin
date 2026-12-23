"""Opt-in checks against prepared Metal or CUDA applications on the selected host."""

import json
import os
import shutil
import subprocess
import sys
import unittest

from workspace import Client


class GPU(Client):
    def build(self, language):
        bundle = self.run_op("sdk", language=language)
        for name, source in bundle["files"].items():
            (self.root / name).write_text(source)
        subprocess.run(bundle["build"], cwd=self.root, timeout=120, check=True)
        plan = bundle["plan"]
        plan["cwd"] = str(self.root)
        return plan

    def record(self, plan, name):
        preview = self.run_op("preview", plan=plan)
        self.assertTrue(preview["admissible"], preview["sources"])
        rid = self.run_op("record", request=name, plan=plan, preview=preview)["id"]
        summary = self.wait(rid)
        self.assertEqual(summary["status"], "complete", summary["summary"])
        return rid

    def query(self, rid, source, **options):
        return self.run_op(
            "query", id=rid, source=source, limit=1000, query={"op": "gpu"}, **options
        )

    @unittest.skipUnless(sys.platform == "darwin", "Apple Silicon required")
    def test_metal(self):
        observer = self.run_op("discover", mode="prepared")["gpu"]["metal"]
        devices = {d["registry_id"]: d for d in observer["devices"]}
        plan = self.build("metal")
        plan["argv"].append("mixed")
        plan["gpu"] = dict(passes=[["timestamp"], ["timestamp"]], max_passes=2)
        self.run_op("preview", reject=True, plan=plan)
        plan["gpu"]["allow_replay"] = True
        preview = self.run_op("preview", plan=plan)["effects"]["gpu"]
        advertised = {d["registry_id"]: d for d in preview["observer_devices"]}
        self.assertEqual(advertised.keys(), devices.keys())
        self.assertEqual(preview["additional_executions"], 1)
        rid = self.record(plan, "mixed")
        report = self.query(rid, "metal.compute")
        membership = report["result"]["pass_membership"]
        self.assertEqual(len(membership), 4)
        for group in membership:
            self.assertEqual(group.get("execution_count"), 2, group)
            self.assertEqual(group["independent_trials_added"], 0)
        for i in (0, 1):
            rows = [r for r in report["rows"] if r["pass"] == i]
            commands = [r for r in rows if r["name"] == "gpu_execution"]
            self.assertEqual(len(commands), 4)
            self.assertEqual(len({r["queue_id"] for r in commands}), 2)
            render = next(r for r in commands if r["operation"] == "render-1")["result"]
            self.assertEqual([c["stage"] for c in render["counter_pairs"]], ["vertex", "fragment"])
            self.assertEqual(render["additional_encoder"]["counter_pairs"][0]["stage"], "compute")
            self.assertIsNone(render["draw_attribution"])
            self.assertTrue(all(c["valid"] for c in render["counter_pairs"]))
            self.assertTrue(any("duration" in r.get("resource_lifetime", {}) for r in rows))
        original = next(
            a for a in self.run_op("get", id=rid)["originals"] if a["format"] == "jsonl"
        )
        path = self.root / "retained.jsonl"
        self.run_op("export", id=rid, artifact=original["id"], path=str(path), request="export")
        native = [json.loads(line) for line in path.read_text().splitlines()]
        selected = next(r for r in native if r["name"] == "Metal device" and r["selected"])
        key = selected["registry_id"]
        for field in ("device", "unified_memory", "stage_sampling", "available_counter_sets"):
            self.assertEqual(selected[field], devices[key][field])
        self.assertEqual(advertised[key]["advertised_by_pass"], [True, True])
        self.assertEqual([r["pass"] for r in native if r["name"] == "gpu_pass_end"], [0, 1])
        (self.root / "probe").unlink()
        self.assertEqual(self.query(rid, "metal.compute", revision=report["revision"]), report)

    @unittest.skipUnless(
        shutil.which("nvcc") and os.environ.get("HUNIN_CUDA_TEST"), "CUDA 12.9 device required"
    )
    def test_cuda(self):
        plan = self.build("cuda")
        plan["gpu"] = dict(
            passes=[["sm__warps_active.avg.pct_of_peak_sustained_active"], ["dram__bytes.sum"]],
            max_passes=2,
        )
        self.run_op("preview", reject=True, plan=plan)
        plan["gpu"]["allow_replay"] = True
        rid = self.record(plan, "cuda")
        report = self.query(rid, "cuda.events")
        self.assertEqual(report["result"]["pass_membership"][0]["execution_count"], 2)
        for i in (0, 1):
            rows = [r for r in report["rows"] if r["pass"] == i]
            kernels = [r for r in rows if r.get("role") == "kernel"]
            self.assertEqual(len(kernels), 6)
            nodes = [r["submission"] for r in kernels if r["submission"]["status"] == "graph node"]
            self.assertEqual(len(nodes), 4)
            self.assertEqual(len({(r["graph_launch"], r["node"]) for r in nodes}), 4)
            self.assertEqual(len({r["node"] for r in nodes}), 2)
            graphs = [r for r in rows if r.get("role") == "application" and r.get("graph")]
            self.assertEqual(len(graphs), 2)
            self.assertEqual(graphs[0]["dependencies"], [graphs[0]["nodes"]])
            self.assertTrue(any(r["result"].get("host_wait_ns") for r in rows))
            self.assertTrue(any(r["result"].get("memory", {}).get("transfer") for r in rows))
        metrics = [r["result"] for r in report["rows"] if r["kind"] == "gpu.metric"]
        self.assertIn("achieved_occupancy_percent", metrics[0])
        self.assertIn("traffic_bytes", metrics[1])
        sdk = self.run_op("sdk", language="cuda")
        subprocess.run(sdk["catalog_build"], cwd=self.root, timeout=120, check=True)
        original = next(
            a for a in self.run_op("get", id=rid)["originals"] if a["format"] == "jsonl"
        )
        path = self.root / "cuda.jsonl"
        self.run_op("export", id=rid, artifact=original["id"], path=str(path), request="export")
        native = [json.loads(line) for line in path.read_text().splitlines()]
        schedules = [row for row in native if row["name"] == "counter_schedule"]
        images = [row for row in native if row["name"] == "cupti_image"]
        self.assertEqual(len(images), 2)
        catalog = self.root / ("catalog.exe" if os.name == "nt" else "catalog")
        for schedule, image, metric in zip(schedules, images, metrics, strict=True):
            data = self.root / "image.bin"
            data.write_bytes(bytes.fromhex(image["counter_data_hex"]))
            offline = subprocess.check_output(
                [catalog, "--read", schedule["chip"], schedule["metrics"], data],
                cwd=self.root,
                timeout=30,
            )
            self.assertEqual(json.loads(offline)["value"], metric["value"])


if __name__ == "__main__":
    unittest.main()
