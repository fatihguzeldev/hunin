"""Opt-in checks against prepared Metal or CUDA applications on the selected host."""

import base64
import json
import os
import shutil
import struct
import subprocess
import sys
import time
import unittest

from workspace import Client, ROOT


class GPU(Client):
    def build(self, language, witness=False, busy=False):
        bundle = self.run_op("sdk", language=language)
        for name, source in bundle["files"].items():
            if witness and name == "main.swift":
                begin = "for passIndex in 0..<capture.passCount {"
                self.assertIn(begin, source)
                source = source.replace(
                    begin,
                    begin + r' try Data().write(to: URL(fileURLWithPath: "pass-\(passIndex)"))',
                )
            if witness and name == "probe.cu":
                begin = "for (size_t p = 0; p < passes; ++p) {"
                self.assertIn(begin, source)
                source = source.replace(
                    begin, begin + ' std::ofstream("pass-" + std::to_string(p)) << p;'
                )
                if busy:
                    source = source.replace(
                        "std::string mode =",
                        "CUpti_SubscriberHandle prior; CUPTI(cuptiSubscribe(&prior,trace::cloned,nullptr)); "
                        "std::string mode =",
                    ).replace("? 64 : 0);", "? 64 : 0); CUPTI(cuptiUnsubscribe(prior));")
            (self.root / name).write_text(source)
        subprocess.run(bundle["build"], cwd=self.root, timeout=120, check=True)
        plan = bundle["plan"]
        plan["cwd"] = str(self.root)
        return plan

    def check_unavailable(self, language, helper, counter, busy=False):
        plan = self.build(language, witness=True, busy=busy)
        plan["gpu"] = dict(passes=[[counter], [counter]], max_passes=2)
        self.run_op("preview", reject=True, plan=plan)
        self.run_op("record", reject=True, request="denied", plan=plan)
        self.assertEqual(list(self.root.glob("pass-*")), [])
        plan["gpu"]["allow_replay"] = True
        for optional in (False, True):
            plan["sources"] = ["process", dict(id=helper, optional=optional)]
            preview = self.run_op("preview", plan=plan)
            self.assertTrue(preview["admissible"])
            rid = self.run_op("record", plan=plan, preview=preview, request=f"denied-{optional}")[
                "id"
            ]
            item = self.run_op("wait", id=rid, timeout_ms=30000, expected_exit=int(not optional))
            process, source = item["summary"]["sources"]
            self.assertEqual(item["summary"]["execution"]["released"], optional, item)
            if optional:
                self.assertEqual(item["status"], "complete", item)
                self.assertEqual(process["status"], "complete")
                self.assertEqual(source["status"], "unavailable")
                self.assertEqual(source["unavailable_at"], "preparation")
                self.assertTrue(source["reason"])
                if busy:
                    self.assertIn("another CUPTI subscriber", source["reason"])
                self.assertEqual(source["observations"], 0)
                self.assertFalse(item["originals"])
                self.assertEqual(list(self.root.glob("pass-*")), [self.root / "pass-0"])
            else:
                self.assertEqual(item["status"], "failed")
                self.assertEqual(list(self.root.glob("pass-*")), [])

    @unittest.skipUnless(sys.platform == "darwin", "Apple Silicon required")
    def test_metal_unavailable(self):
        self.check_unavailable("metal", "metal.compute", "missing_counter_set")

    @unittest.skipUnless(
        shutil.which("nvcc") and os.environ.get("HUNIN_CUDA_TEST"), "CUDA 12.9 device required"
    )
    def test_cuda_unavailable(self):
        self.check_unavailable("cuda", "cuda.events", "missing_counter.sum")

    @unittest.skipUnless(
        shutil.which("nvcc") and os.environ.get("HUNIN_CUDA_TEST"), "CUDA 12.9 device required"
    )
    def test_cuda_busy(self):
        self.check_unavailable("cuda", "cuda.events", "dram__bytes.sum", busy=True)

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

    def with_competitor(self, plan):
        competitor = self.root / "competitor"
        subprocess.run(
            ["swiftc", ROOT / "tests/fixtures/metal_competitor.swift", "-o", competitor],
            check=True,
            timeout=120,
        )
        with subprocess.Popen([competitor], cwd=self.root) as other:
            try:
                deadline = time.monotonic() + 8
                while not (self.root / "ready").exists():
                    self.assertIsNone(other.poll())
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.01)
                rid = self.record(plan, "mixed")
            finally:
                (self.root / "stop").touch()
            self.assertEqual(other.wait(timeout=10), 0)
        return rid, other.pid, json.loads((self.root / "intervals").read_text())

    def check_image(self, checks, width):
        self.assertEqual(checks["overlap_pixels"], width * 64)
        self.assertEqual(checks["checked_pixels"], 4096)
        self.assertEqual(checks["rgba8_word_sum"], 4096 * 0xFF0000FF + 64 * width * 0xFF00)

    def check_counter_bytes(self, raw, result):
        data = base64.b64decode(raw["counter_bytes"], validate=True)
        words = [n for (n,) in struct.iter_unpack("<Q", data)]
        self.assertEqual(words, raw["raw_uint64_samples"])
        self.assertEqual(words, [p[k] for p in result["counter_pairs"] for k in ("start", "end")])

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
        rid, other, intervals = self.with_competitor(plan)
        report = self.query(rid, "metal.compute")
        pids = {r["pid"] for r in report["rows"]}
        self.assertEqual(len(pids), 1)
        self.assertNotIn(other, pids)
        stages = {}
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
            stages.update({r["command_buffer"]: r["result"] for r in commands})
            draw = next(r for r in commands if r["operation"] == "render-1")
            render = draw["result"]
            self.assertTrue(all(render[k] > 0 for k in ("tile_width", "tile_height")))
            self.assertEqual([d["scissor"] for d in render["declared_draws"]], [[0, 0, 64, 64]] * 2)
            blit = next(r for r in commands if r["operation"] == "transfer-1")
            self.assertEqual(blit["dependencies"][0]["command_buffer"], draw["command_buffer"])
            self.assertEqual(
                blit["result"]["memory"]["source_memory"]["resource"],
                render["color_attachments"][0]["resource"],
            )
            self.assertIsNone(render["queue_delay"])
            self.assertEqual(
                render["additional_encoder"]["memory"]["requested"]["bytes"], 65536 * 8
            )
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
        target = [r for r in native if r["name"] == "gpu_execution"]
        lo = min(r["gpu_start_s"] for r in target)
        hi = max(r["gpu_end_s"] for r in target)
        self.assertTrue(any(lo <= start < end <= hi for start, end in intervals))
        for raw in target:
            result = stages[raw["command_buffer"]]
            self.check_counter_bytes(raw, result)
            if "additional_encoder" in raw:
                self.check_counter_bytes(raw["additional_encoder"], result["additional_encoder"])
        for event in native:
            if event["name"] == "gpu_pass_end":
                self.check_image(event["checks"], 64)
        (self.root / "probe").unlink()
        self.assertEqual(self.query(rid, "metal.compute", revision=report["revision"]), report)

    @unittest.skipUnless(sys.platform == "darwin", "Apple Silicon required")
    def test_metal_controls(self):
        plan = self.build("metal")
        for mode in ("baseline", "strided", "arithmetic", "small", "changed"):
            with self.subTest(mode=mode):
                plan["argv"] = ["./probe", mode]
                rounds = 64 if mode == "arithmetic" else 0
                first = 1777
                for _ in range(rounds):
                    first = (first * 1664525 + 1013904223) & 0xFFFFFFFF
                plan["checks"]["stdout"] = f"{first}\n"
                if mode == "changed":
                    plan["gpu"] = dict(passes=[["timestamp"]] * 2, max_passes=2, allow_replay=True)
                report = self.query(self.record(plan, mode), "metal.compute")
                summaries = [r for r in report["rows"] if r["name"] == "gpu_pass_end"]
                self.assertEqual(len(summaries), 2 if mode == "changed" else 1)
                for end in summaries:
                    self.assertEqual(
                        end["workload_state"]["stride"], 17 if mode == "strided" else 1
                    )
                    self.assertEqual(end["workload_state"]["rounds"], rounds)
                    self.assertEqual(end["checks"]["first"], first)
                    self.check_image(end["checks"], 32 if mode == "small" or end["pass"] else 64)
                if mode == "changed":
                    groups = report["result"]["pass_membership"]
                    self.assertEqual(len(groups), 4)
                    self.assertEqual({g["status"] for g in groups}, {"withheld"})
                    self.assertEqual(sum(r["name"] == "gpu_execution" for r in report["rows"]), 8)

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
        by_name = {r["name"]: r for r in report["rows"]}
        access = by_name["counter_access"]
        self.assertTrue(access["result"]["range_profiler_enabled"])
        self.assertEqual(access["result"]["prepared_groups"], 2)
        self.assertEqual(access["context"], by_name["CUPTI range support"]["context"])
        self.assertIsInstance(by_name["CUPTI device"]["result"]["mig_enabled"], bool)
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
            definition = json.loads(
                subprocess.check_output(
                    [catalog, "--describe", schedule["chip"], schedule["metrics"]],
                    cwd=self.root,
                    timeout=30,
                )
            )
            self.assertEqual(definition["name"], metric["metric"])
            data = self.root / "image.bin"
            data.write_bytes(bytes.fromhex(image["counter_data_hex"]))
            offline = subprocess.check_output(
                [catalog, "--read", schedule["chip"], schedule["metrics"], data],
                cwd=self.root,
                timeout=30,
            )
            projected = json.loads(offline)
            for key, value in definition.items():
                self.assertEqual(projected[key], value)
            self.assertEqual(projected["value"], metric["value"])


if __name__ == "__main__":
    unittest.main()
