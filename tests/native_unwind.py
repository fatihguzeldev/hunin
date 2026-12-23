"""Exercise optimized native frames, thread separation and independent symbols."""

import ctypes
import hashlib
import json
import os
import subprocess
import sys
import time
import unittest
import uuid
from pathlib import Path
from unittest.mock import patch

from workspace import Client

MAC = sys.platform == "darwin"
FIXTURE = Path(__file__).with_name("fixtures") / "unwind.c"
OPTIMIZED = ["-O3", "-g", "-fomit-frame-pointer", "-fasynchronous-unwind-tables"]


class Unwind(Client):
    def run_tool(self, *args):
        return subprocess.check_output(args, cwd=self.root, text=True)

    def build_library(self):
        lib = self.root / ("libhot.dylib" if MAC else "libhot.so")
        self.run_tool("cc", *OPTIMIZED, "-fPIC", "-c", FIXTURE, "-o", "hot.o")
        shared = ["-dynamiclib", "-Wl,-install_name,@rpath/libhot.dylib"] if MAC else ["-shared"]
        self.run_tool("cc", *shared, "-pthread", "hot.o", "-o", lib)
        if MAC:
            self.run_tool("dsymutil", lib)
        return lib

    def build(self, language, helper=True):
        lib = self.build_library()
        if MAC and helper:
            sdk = self.run_op("sdk", language="macos-unwind")
            (self.root / "unwind.c").write_text(sdk["files"]["unwind.c"])
            self.run_tool(*sdk["prepare"])
        exe = self.root / "work"
        if language == "rust":
            (self.root / "main.rs").write_text(
                """extern "C" { fn hot_library() -> i32; }
#[inline(never)]
#[no_mangle]
pub fn measured() -> i32 { unsafe { hot_library() + 1 } }
fn main() {
    std::fs::write("started",b"yes").unwrap();
    println!("{}", measured());
}
"""
            )
            self.run_tool(
                "rustc",
                "-O",
                "-g",
                "-Cforce-frame-pointers=no",
                "-Cforce-unwind-tables=yes",
                *(["-Clink-arg=unwind.o"] if MAC and helper else []),
                "main.rs",
                "-L.",
                "-lhot",
                "-Clink-arg=-Wl,-rpath," + str(self.root),
                "-o",
                exe,
            )
        else:
            main = self.root / ("main.c" if language == "c" else "main.cpp")
            main.write_text(
                """#include <stdio.h>
#ifdef __cplusplus
extern "C"
#endif
int hot_library(void);
__attribute__((noinline)) int measured(void) { return hot_library() + 1; }
int main(void) {
    FILE *file = fopen("started","w");
    if (!file) return 2;
    fclose(file);
    printf("%d\\n", measured());
    return 0;
}
"""
            )
            compiler = "cc" if language == "c" else "c++"
            self.run_tool(compiler, *OPTIMIZED, "-c", main, "-o", "main.o")
            self.run_tool(
                compiler,
                "main.o",
                *(["unwind.o"] if MAC and helper else []),
                "-L.",
                "-lhot",
                "-Wl,-rpath," + str(self.root),
                "-o",
                exe,
            )
        if MAC and language != "rust":
            self.run_tool("dsymutil", exe)
        return exe, lib

    def debug(self, path):
        return self.root / (path.name + ".dSYM") / "Contents/Resources/DWARF" / path.name

    def test_reload_keeps_builds_separate_when_an_address_is_reused(self):
        self.reload_images(universal=False)

    @unittest.skipUnless(MAC, "Mach-O universal bundles")
    def test_universal_plugins_and_debug_files_at_a_reused_address(self):
        plan, question = self.reload_images(universal=True)
        # Offer the first image with only the second build's dSYM, plus
        # foreign slices carrying deliberately duplicated native UUIDs.
        first = self.root / "first.so"
        other = self.root / "other.so"
        arch = os.uname().machine
        foreign = "x86_64" if arch == "arm64" else "arm64"

        def foreign_copy(source, destination):
            self.run_tool("lipo", source, "-thin", foreign, "-output", destination)
            uuids = {}
            for line in self.run_tool("dwarfdump", "--uuid", source).splitlines():
                _, token, cpu, _ = line.split(maxsplit=3)
                uuids[cpu.strip("()")] = uuid.UUID(token).bytes
            data = destination.read_bytes()
            self.assertEqual(data.count(uuids[foreign]), 1)
            destination.write_bytes(data.replace(uuids[foreign], uuids[arch]))

        image = self.root / "wrong.node"
        debug = self.debug(first).with_name("wrong.dwarf")
        foreign_copy(other, image)
        foreign_copy(self.debug(first), debug)
        wrong = self.run_op("import", request="foreign", path=str(debug), format="macho-debug")
        ref = dict(recording=wrong["id"], artifact=wrong["original"]["id"])
        reason = self.run_op("query", **question, query=dict(op="ranking", symbols=ref), reject=True)
        self.assertIn("no frame matches", reason)
        inputs = [self.root / "Plugin", self.debug(other), image, debug, Path(__file__).resolve()]
        plan["inputs"] = list(map(str, inputs))
        rid = self.run_op("record", request="foreign-inputs", plan=plan)["id"]
        item = self.wait(rid)
        self.assertTrue(all(c["passed"] for c in item["summary"]["checks"]))
        rows = self.run_op("query", **(question | {"id": rid}))["rows"]
        issues = {r["input"]: r["reason"] for r in rows if "input" in r}
        self.assertEqual(issues, {
            str(image.resolve()): "no matching Mach-O architecture",
            str(debug.resolve()): "no matching Mach-O architecture",
            str(self.debug(other).resolve()): "dSYM build or architecture mismatch",
        })
        shared = [
            f for r in rows for f in r.get("stack", []) if f.get("image_role") == "shared_object"
        ]
        self.assertTrue(shared)
        self.assertEqual(
            {f["image_sha256"] for f in shared}, {hashlib.sha256(first.read_bytes()).hexdigest()}
        )
        self.assertTrue(all("debug_sha256" not in f and f.get("line") is None for f in shared))

    def reload_images(self, *, universal):
        fixture = FIXTURE.with_name("reload.c")
        inputs, builds = [], {}
        arches = ["-arch", "arm64", "-arch", "x86_64"] if universal else []
        shared = ("-bundle" if universal else "-dynamiclib") if MAC else "-shared"
        for stem, name, value in [("first", "alpha_spin", 1000), ("other", "bravo_spin", 777)]:
            lib = self.root / (stem + ".so")
            self.run_tool(
                "cc",
                *arches,
                *OPTIMIZED,
                "-fPIC",
                f"-DHOT={name}",
                f"-DRESULT={value}",
                "-c",
                fixture,
                "-o",
                stem + ".o",
            )
            self.run_tool("cc", *arches, shared, stem + ".o", "-o", lib)
            selected = lib
            if universal:
                selected = self.root / ("Plugin" if stem == "first" else "addon.node")
                os.link(lib, selected)
            inputs.append(str(selected))
            if MAC:
                self.run_tool("dsymutil", lib)
                inputs.append(str(self.debug(lib)))
            builds[name] = hashlib.sha256(lib.read_bytes()).hexdigest()
        if MAC:
            sdk = self.run_op("sdk", language="macos-unwind")
            (self.root / "unwind.c").write_text(sdk["files"]["unwind.c"])
            self.run_tool(*sdk["prepare"], *arches)
        exe = self.root / "work"
        self.run_tool("cc", *arches, *OPTIMIZED, "-c", fixture, "-o", "main.o")
        self.run_tool("cc", *arches, "main.o", "unwind.o" if MAC else "-ldl", "-o", exe)
        if MAC:
            self.run_tool("dsymutil", exe)
            inputs.append(str(self.debug(exe)))
        if universal:
            # Reviewed build intermediates can contain a fat table and
            # even use a plugin filename. Neither is a loaded image.
            intermediate = self.root / "intermediate.node"
            os.link(self.root / "main.o", intermediate)
            inputs.extend([str(self.root / "unwind.o"), str(intermediate)])
        source = "macos.unwind" if MAC else "linux.unwind"
        plan = dict(
            mode="prepared" if MAC else "launch",
            argv=[str(exe)],
            cwd=str(self.root),
            inputs=inputs,
            sources=[source],
            interval_ms=25,
            checks={"exit_code": 0, "stdout": "1777\n"},
        )
        offer = self.run_op("preview", plan=plan)
        self.assertTrue(offer["admissible"], offer["sources"])
        log = self.root / "loaded"
        if universal:
            arch = os.uname().machine
            foreign = "x86_64" if arch == "arm64" else "arm64"
            self.run_tool("lipo", exe, "-thin", arch, "-output", "native")
            self.run_tool("cc", "-arch", foreign, "main.o", "-o", "unlinked")
            mixed = self.root / "mixed"
            self.run_tool("lipo", "-create", "native", "unlinked", "-output", mixed)
            bad = plan | {"argv": [str(mixed)]}
            refused = self.run_op("preview", plan=bad)
            self.assertFalse(refused["admissible"])
            self.assertIn("every slice", refused["sources"][0]["reason"])
            self.run_op("record", request="mixed", plan=bad, reject=True)
        self.assertFalse(log.exists())
        self.assertEqual(self.run_tool(exe), "1777\n")
        log.unlink()
        rid = self.run_op("record", request="reload", plan=plan, preview=offer)["id"]
        item = self.wait(rid)
        self.assertTrue(
            all(c["passed"] for c in item["summary"]["checks"]), item["summary"]["sources"]
        )
        # The loader, independently of the profiler, supplies the live PCs.
        entries = [
            (name, int(base, 16), int(pc, 16))
            for name, base, pc in map(str.split, log.read_text().splitlines())
        ]
        self.assertEqual([name for name, _, _ in entries], list(builds))
        self.assertEqual(entries[0][1:], entries[1][1:], entries)
        question = dict(id=rid, source=source, limit=1000)
        rows = self.run_op("query", **question)["rows"]
        if universal:
            self.assertEqual([r for r in rows if r.get("input")], [])
        frames = []
        for row in rows:
            stack = row.get("stack", [])
            for frame in stack:
                if frame.get("name") in builds:
                    phase = frame["name"].replace("_spin", "_phase")
                    self.assertIn(phase, [f.get("name") for f in stack])
                    frames.append(frame)
        positions = []
        for name, base, entry in entries:
            current = [f for f in frames if f["name"] == name]
            self.assertTrue(current, item["summary"]["sources"])
            positions.append({f["mapping_generation"] for f in current})
            if universal:
                frame = current[0]
                caller = next(
                    f for row in rows for f in row.get("stack", []) if f.get("name") == name.replace("_spin", "_phase")
                )
                self.assertEqual(caller["image_sha256"], hashlib.sha256(exe.read_bytes()).hexdigest())
                self.assertIn("image_slice", caller)
                self.assertIn("debug_slice", caller)
                lib = self.root / ("first.so" if name == "alpha_spin" else "other.so")
                arch = os.uname().machine
                for role, image in [("image", lib), ("debug", self.debug(lib))]:
                    thin = self.root / "selected"
                    self.run_tool("lipo", image, "-thin", arch, "-output", thin)
                    part = frame[role + "_slice"]
                    data = image.read_bytes()
                    self.assertEqual(frame[role + "_sha256"], hashlib.sha256(data).hexdigest())
                    start = part["offset"]
                    self.assertEqual(data[start:start + part["size"]], thin.read_bytes())
                    self.assertEqual(part["sha256"], hashlib.sha256(thin.read_bytes()).hexdigest())
                    self.assertIn(frame["build"], self.run_tool("dwarfdump", "--uuid", thin))
                    thin.unlink()
                independent = self.run_tool(
                    "atos", "-arch", arch, "-o", self.debug(lib), hex(frame["virtual_address"])
                )
                self.assertIn(name, independent)
                self.assertIn(":" + str(frame["line"]), independent)
            for f in current:
                self.assertEqual(f["image_sha256"], builds[name])
                pc = int(f["address"], 16) - int(f["return_address"])
                self.assertGreaterEqual(pc, entry)
                self.assertEqual(pc - base, f["virtual_address"])
        self.assertLess(max(positions[0]), min(positions[1]))
        ranking = self.run_op("query", **question, query=dict(op="ranking"))["rows"]
        self.assertEqual(
            {
                f["name"]: f["image_sha256"]
                for f in (r["frame"] for r in ranking)
                if f.get("name") in builds
            },
            builds,
        )
        # Resolve with the second build alone. Matching addresses in the
        # first library must retain their original resolution.
        other = self.root / "other.so"
        debug = self.debug(other) if MAC else self.root / "other.debug"
        if not MAC:
            self.run_tool("objcopy", "--only-keep-debug", other, debug)
        symbol = self.run_op(
            "import",
            request="symbols",
            path=str(debug),
            format="macho-debug" if MAC else "elf-debug",
        )
        ref = dict(recording=symbol["id"], artifact=symbol["original"]["id"])
        ranked = self.run_op("query", **question, query=dict(op="ranking", symbols=ref))["rows"]
        projected = {r["frame"].get("name"): r["frame"] for r in ranked}
        self.assertNotIn("prior_frame", projected["alpha_spin"])
        self.assertEqual(
            projected["bravo_spin"]["prior_frame"]["image_sha256"], builds["bravo_spin"]
        )
        if universal:
            self.assertEqual(projected["bravo_spin"]["debug_sha256"], symbol["original"]["sha256"])
            self.assertEqual(
                projected["bravo_spin"]["debug_slice"],
                projected["bravo_spin"]["prior_frame"]["debug_slice"],
            )
        return plan, question

    @unittest.skipUnless(MAC, "prepared Mach helper")
    def test_wrong_stack_channel_owner_prevents_release(self):
        sdk = self.run_op("sdk", language="macos-unwind")
        helper = sdk["files"]["unwind.c"].replace("data->pid = getpid();", "data->pid = 0;")
        self.assertNotEqual(helper, sdk["files"]["unwind.c"])
        (self.root / "unwind.c").write_text(helper)
        self.run_tool(*sdk["prepare"])
        (self.root / "main.c").write_text(
            '#include <stdio.h>\nint main(void){return !fopen("started","w");}\n'
        )
        exe = self.root / "work"
        self.run_tool("cc", "main.c", "unwind.o", "-o", exe)
        plan = dict(mode="prepared", argv=[str(exe)], cwd=str(self.root), sources=["macos.unwind"])
        offer = self.run_op("preview", plan=plan)
        self.assertTrue(offer["admissible"])
        rid = self.run_op("record", request="owner", plan=plan, preview=offer)["id"]
        report = self.run_op("wait", id=rid, expected_exit=1)
        execution = report["summary"]["execution"]
        self.assertFalse(execution["released"])
        self.assertIn("stack helper process changed", execution["stop_reason"])
        self.assertFalse((self.root / "started").exists())

    @unittest.skipUnless(sys.implementation.name == "cpython", "CPython native call tracing")
    def test_python_calls_and_loaded_native_code(self):
        lib = self.build_library()
        script = self.root / "probe.py"
        script.write_text("""import ctypes, math, os, sys, threading, time
hot = ctypes.CDLL(sys.argv[1]).hot_library
def measured():
    return hot() + int(math.sqrt(1))
with open("starts", "a") as file:
    print(os.getpid(), threading.get_native_id(), file=file)
print(measured())
if sys.platform == 'darwin':
    # Leave the process available for the post-sample lifetime check.
    time.sleep(1.5)
""")
        source = "macos.sample" if MAC else "linux.unwind"
        plan = dict(
            mode="prepared",
            argv=[sys.executable, str(script), str(lib)],
            cwd=str(self.root),
            inputs=[str(script), str(self.debug(lib) if MAC else lib)],
            sources=["python.calls", source],
            interval_ms=30,
            function="measured",
            checks=dict(exit_code=0, stdout="1777\n"),
        )
        offer = self.run_op("preview", plan=plan)
        self.assertTrue(offer["admissible"], offer["sources"])
        starts = self.root / "starts"
        self.assertFalse(starts.exists())
        self.assertEqual(self.run_tool(*plan["argv"]), "1777\n")
        starts.unlink()
        rid = self.run_op("record", request="python-native", plan=plan, preview=offer)["id"]
        item = self.wait(rid)
        self.assertTrue(
            all(c["passed"] for c in item["summary"]["checks"]), item["summary"]["sources"]
        )
        pid, tid = map(int, starts.read_text().split())
        self.assertEqual(int((self.root / "main.tid").read_text()), tid)
        events = self.run_op("query", id=rid, source="python.calls")["rows"]
        calls = [r for r in events if r.get("function") in ("measured", "sqrt")]
        self.assertEqual([r["name"] for r in calls], ["call", "c_call", "c_return", "return"])
        self.assertTrue(all(r["pid"] == pid and r["native_tid"] == tid for r in calls))
        self.assertEqual(calls[0]["domain"], "python_frame")
        self.assertEqual(calls[1]["domain"], "native_call")
        self.assertEqual(calls[1]["native_module"], "math")
        self.assertEqual(calls[1]["caller"]["code_instance"], calls[0]["frame_code_instance"])
        rows = self.run_op("query", id=rid, source=source, limit=1000)["rows"]
        hot = [
            (r, f)
            for r in rows
            for f in r.get("stack", [])
            if f.get("name") == "arithmetic"
            or MAC
            and f.get("name") == "hot_library"
            and len(f["addresses"]) > 1
        ]
        if not hot:
            self.fail(str((item["summary"]["sources"], self.run_op("get", id=rid)["originals"])))
        reviewed = self.debug(lib) if MAC else lib
        key = "debug_sha256" if MAC else "image_sha256"
        digest = hashlib.sha256(reviewed.read_bytes()).hexdigest()
        uuid = self.run_tool("dwarfdump", "--uuid", lib) if MAC else None
        for row, frame in hot:
            self.assertEqual(row["pid"], pid)
            self.assertEqual(row["worker" if MAC else "tid"], tid)
            self.assertEqual(row.get("target"), calls[0]["target"], rows[0])
            if MAC:
                self.assertNotIn("time_ns", row)
                self.assertIn(frame["build"], uuid)
                if len(frame["addresses"]) > 1:
                    # Several PCs in one aggregate have no unique inline site.
                    self.assertNotIn("debug_sha256", frame)
                    continue
            self.assertIn("hot_library", [v["name"] for v in frame["inline_chain"]])
            self.assertEqual(frame[key], digest)
        if not MAC:
            # The Python frame starts before ctypes enters the library.
            # The builtin math call is strictly after the library returns.
            begin = calls[0]["time_ns"] + calls[0]["alignment_uncertainty_ns"]
            end = calls[1]["time_ns"] - calls[1]["alignment_uncertainty_ns"]
            self.assertTrue(
                any(begin < r["time_bounds"][0] <= r["time_bounds"][1] < end for r, _ in hot)
            )

    def test_retained_debug_file_reinterprets_only_the_new_selection(self):
        exe, lib = self.build("c")
        if MAC:
            debug = self.debug(lib)
        else:
            debug = self.root / "libhot.debug"
            self.run_tool("objcopy", "--only-keep-debug", lib, debug)
            self.run_tool("strip", "--strip-debug", lib)
        source = "macos.unwind" if MAC else "linux.unwind"
        plan = dict(argv=[str(exe)], cwd=str(self.root), inputs=[str(lib)], sources=[source],
                    mode="prepared" if MAC else "launch", interval_ms=40)
        rid = self.run_op("record", plan=plan, request="unwind")["id"]
        item = self.wait(rid)
        self.assertEqual(item["status"], "complete", item["summary"]["sources"])
        (self.root / "started").unlink()
        question = dict(id=rid, source=source, query=dict(op="ranking"))
        version = self.run_op("query", **question)["revision"]
        saved = self.run_op("save", title="initial", request="first", revision=version, **question)
        before = self.run_op("get", id=saved["id"])["result"]
        self.assertNotIn("arithmetic", [r["frame"].get("name") for r in before["rows"]])
        receipt = self.run_op("import", request="debug", path=str(debug),
                              format="macho-debug" if MAC else "elf-debug")
        ref = dict(recording=receipt["id"], artifact=receipt["original"]["id"])
        hold = debug.rename(self.root / "moved")
        lib.unlink()
        exe.unlink()
        query = dict(op="ranking", symbols=ref)
        preview = self.run_op("reevaluate", id=saved["id"], query=query)
        answer = preview["answer"]
        report = answer["result"]["symbolization"]
        self.assertEqual(report["sha256"], hashlib.sha256(hold.read_bytes()).hexdigest())
        self.assertGreater(report["resolved"], 0)
        self.assertEqual(preview["changes"]["frame_mappings"], "changed")
        self.assertEqual(answer["result"]["total"], before["result"]["total"])
        hot = next(r["frame"] for r in answer["rows"] if r["frame"].get("name") == "arithmetic")
        self.assertEqual(hot["prior_frame"]["address"], hot["address"])
        self.assertEqual(hot["debug_sha256"], report["sha256"])
        addr = hex(hot["virtual_address"])
        if MAC:
            check = self.run_tool("atos", "-o", hold, "-i", addr)
        else:
            check = self.run_tool("addr2line", "-f", "-i", "-e", hold, addr)
        self.assertIn("arithmetic", check)
        self.assertIn(":" + str(hot["line"]), check)
        hold.unlink()
        updated = self.run_op("save_reevaluation", id=saved["id"], query=query, title="resolved",
                              request="second", revision=preview["revision"])
        current = self.run_op("get", id=updated["id"])
        self.assertIn(receipt["id"], current["links"])
        self.assertEqual(current["recordings"], [rid])
        self.assertEqual(current["result"]["rows"], answer["rows"])
        self.assertEqual(self.run_op("get", id=saved["id"])["result"], before)
        self.assertFalse((self.root / "started").exists())
        allowed = {k: True for k in [rid, saved["id"], updated["id"]]}
        policy = self.root / "policy.json"
        policy.write_text(json.dumps(dict(project=self.identity, items=allowed)))
        with patch.dict(os.environ, HUNIN_SCOPE_FILE=str(policy)):
            self.run_op("reevaluate", id=saved["id"], query=query, reject=True)
            self.run_op("get", id=updated["id"], reject=True)

    def exercise(self, language):
        exe, lib = self.build(language)
        if MAC:
            inputs = [str(lib), str(self.debug(lib)), str(self.debug(exe))]
            src = "macos.unwind"
        else:
            libc = next(
                line.split("=>")[1].strip().split()[0]
                for line in self.run_tool("ldd", exe).splitlines()
                if "libc.so." in line
            )
            inputs = [str(lib), libc]
            src = "linux.unwind"
        plan = {
            "argv": [str(exe)],
            "cwd": str(self.root),
            "sources": [src],
            "mode": "prepared" if MAC else "launch",
            "inputs": inputs,
            "interval_ms": 25,
            "checks": {"exit_code": 0, "stdout": "1777\n"},
        }
        offer = self.run_op("preview", plan=plan)
        self.assertTrue(offer["admissible"], offer["sources"])
        start = self.root / "started"
        self.assertFalse(start.exists())
        self.assertEqual(self.run_tool(exe), "1777\n")
        start.unlink()
        rid = self.run_op("record", plan=plan, preview=offer, request="native")["id"]
        item = self.wait(rid)
        self.assertTrue(start.exists())
        self.assertTrue(all(check["passed"] for check in item["summary"]["checks"]))
        rows = self.run_op("query", id=rid, source=src, limit=1000)["rows"]
        self.assertNotIn("duplicate image UUID", [r.get("reason") for r in rows])
        samples = [row for row in rows if row["kind"] == "sample"]
        self.assertTrue(samples, item["summary"]["sources"])
        self.assertGreaterEqual(len({s["worker"] for s in samples}), 2)
        tids = {int((self.root / path).read_text()) for path in ("main.tid", "sleeper.tid")}
        self.assertTrue(tids <= {s["tid"] for s in samples})
        hot = [
            s
            for s in samples
            if any("measured" in (f.get("name") or "") for f in s["stack"])
            and any(f.get("name") == "arithmetic" for f in s["stack"])
        ]
        self.assertTrue(
            hot, [(s.get("unwind_gap"), [f.get("name") for f in s["stack"]]) for s in samples[:6]]
        )
        row = hot[0]
        self.assertEqual(row["tid"], int((self.root / "main.tid").read_text()))
        self.assertEqual(row["name"], "wall")
        self.assertEqual(row["unit"], "count")
        self.assertEqual(row["ip"], row["stack"][-1]["address"])
        self.assertLessEqual(row["stack_bytes_read"], 65536)
        self.assertTrue(all(k not in row for k in ("sp", "fp", "registers", "stack_bytes")))
        caller = next(f for f in row["stack"] if "measured" in (f.get("name") or ""))
        leaf = row["stack"][-1]
        self.assertEqual(leaf["image_role"], "shared_object")
        self.assertIn("hot_library", [v["name"] for v in leaf["inline_chain"]])
        for frame, path, expected in [(leaf, lib, "arithmetic"), (caller, exe, "measured")]:
            self.assertEqual(frame["image_sha256"], hashlib.sha256(path.read_bytes()).hexdigest())
            addr = hex(frame["virtual_address"])
            if MAC:
                self.assertIn(frame["build"], self.run_tool("dwarfdump", "--uuid", path))
                self.assertEqual(
                    frame["debug_sha256"], hashlib.sha256(self.debug(path).read_bytes()).hexdigest()
                )
                independent = self.run_tool("atos", "-o", self.debug(path), "-i", addr)
            else:
                self.assertIn(frame["build"], self.run_tool("readelf", "-n", path))
                independent = self.run_tool("addr2line", "-f", "-C", "-i", "-e", path, addr)
            self.assertIn(expected, independent)
            self.assertIn(":" + str(frame["line"]), independent)

    @unittest.skipUnless(MAC, "prepared Mach helper")
    def test_missing_helper_and_conflicting_reviewed_dylibs(self):
        src = "macos.unwind"
        exe, lib = self.build("c")
        missing = self.root / "unlinked"
        self.run_tool("cc", "main.o", "-L.", "-lhot", "-Wl,-rpath," + str(self.root), "-o", missing)
        plan = {"mode": "prepared", "argv": [str(missing)], "cwd": str(self.root), "sources": [src]}
        preview = self.run_op("preview", plan=plan)
        self.assertFalse(preview["admissible"])
        self.assertIn("macos-unwind", preview["sources"][0]["reason"])
        self.assertFalse((self.root / "started").exists())
        other = self.root / "duplicate.dylib"
        other.write_bytes(lib.read_bytes() + b"changed")
        plan.update(argv=[str(exe)], inputs=[str(lib), str(other), str(self.debug(lib))])
        rid = self.run_op("record", plan=plan, request="duplicate")["id"]
        report = self.wait(rid)
        rows = self.run_op("query", id=rid, source=src)["rows"]
        self.assertIn(
            "duplicate image UUID", [r.get("reason") for r in rows], report["summary"]["sources"]
        )
        samples = [row for row in rows if row["kind"] == "sample"]
        self.assertTrue(samples)
        self.assertFalse(
            any(f.get("image_role") == "shared_object" for row in samples for f in row["stack"])
        )

    def attach(self, language, competing=False):
        exe, lib = self.build(language, helper=False)
        source = "macos.sample" if MAC else "linux.unwind"
        inputs = [str(self.debug(lib)), str(self.debug(exe))] if MAC else [str(lib)]
        worker = subprocess.Popen(
            [str(exe)],
            cwd=self.root,
            stdout=subprocess.PIPE,
            stdin=subprocess.PIPE,
            env={**os.environ, "HOLD_NATIVE_PROBE": "yes"},
        )
        try:
            deadline = time.monotonic() + 5
            while not (self.root / "sleeper.tid").exists():
                self.assertIsNone(worker.poll())
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.005)
            if competing:
                # Hold a tracer relationship without requesting a stop. Only
                # this opt-in child is involved. Do not change ptrace policy.
                tracer = ctypes.CDLL(None, use_errno=True)
                self.assertEqual(
                    tracer.ptrace(0x4206, worker.pid, 0, 0), 0, os.strerror(ctypes.get_errno())
                )
            plan = {
                "pid": worker.pid,
                "sources": ["process", source],
                "duration_ms": 1700 if MAC else 650,
                "interval_ms": 40,
                "inputs": inputs,
            }
            review = self.run_op("preview", plan=plan)
            self.assertTrue(review["admissible"], review["sources"])
            if MAC:
                restricted = {**plan, "sources": ["macos.unwind"]}
                self.assertFalse(self.run_op("preview", plan=restricted)["admissible"])
            rid = self.run_op("record", plan=plan, preview=review, request="attached")["id"]
            report = self.wait(rid)
            self.assertIsNone(worker.poll())
            if competing:
                status = Path(f"/proc/{worker.pid}/status").read_text()
                self.assertIn(f"TracerPid:\t{os.getpid()}\n", status)
        finally:
            try:
                stdout, _ = worker.communicate(b"x", timeout=6)
            except subprocess.TimeoutExpired:
                worker.kill()
                worker.wait()
                raise
        self.assertEqual(worker.returncode, 0)
        self.assertEqual(stdout, b"1777\n")
        identity = report["summary"]["execution"]["target"]
        process = self.run_op("query", id=rid, source="process")["rows"]
        self.assertGreater(len([r for r in process if r["target"] == identity]), 2)
        rows = self.run_op("query", id=rid, source=source, limit=1000)["rows"]
        if competing:
            self.assertTrue(
                any("PTRACE_SEIZE" in r.get("reason", "") for r in rows),
                report["summary"]["sources"],
            )
            self.assertFalse(any(r["kind"] == "sample" for r in rows))
            return
        self.check_workers(rows, report, identity, worker.pid)
        if MAC:
            # Exercise launch on this exact uninstrumented binary too. A
            # linked macos.unwind helper is not active in either case.
            plan = {
                "argv": [str(exe)],
                "cwd": str(self.root),
                "sources": ["process", source],
                "inputs": inputs,
                "checks": {"exit_code": 0, "stdout": "1777\n"},
            }
            rid = self.run_op("record", plan=plan, request="unprepared")["id"]
            report = self.wait(rid)
            execution = report["summary"]["execution"]
            self.assertTrue(all(check["passed"] for check in report["summary"]["checks"]))
            rows = self.run_op("query", id=rid, source=source, limit=1000)["rows"]
            self.check_workers(rows, report, execution["target"], execution["pid"])

    def check_workers(self, rows, report, identity, pid):
        # sample can omit optimized callers without frame pointers. The
        # prepared control above separately requires the measured caller.
        names = ("arithmetic", "hot_library") if MAC else ("measured",)
        hot = [
            r
            for r in rows
            if any(name in (f.get("name") or "") for f in r.get("stack", []) for name in names)
        ]
        self.assertTrue(hot, report["summary"]["sources"])
        self.assertTrue(all(r.get("target") == identity and r.get("pid") == pid for r in hot))
        main = int((self.root / "main.tid").read_text())
        sleeper = int((self.root / "sleeper.tid").read_text())
        key = "worker" if MAC else "tid"
        self.assertTrue(all(r.get(key) == main for r in hot))
        self.assertTrue(any(r.get(key) == sleeper and r.get("stack") for r in rows))
        if MAC:
            self.assertTrue(
                all(r["kind"] == "macos.sample.aggregate" and "time_ns" not in r for r in hot)
            )
        else:
            self.assertTrue(all(r["kind"] == "sample" and "time_bounds" in r for r in hot))

    def test_attach_c(self):
        self.attach("c")

    def test_attach_cpp(self):
        self.attach("cpp")

    def test_attach_rust(self):
        self.attach("rust")

    @unittest.skipUnless(sys.platform == "linux", "ptrace access control")
    def test_competing_tracer(self):
        self.attach("c", competing=True)

    def test_c(self):
        self.exercise("c")

    def test_cpp(self):
        self.exercise("cpp")

    def test_rust(self):
        self.exercise("rust")


@unittest.skipUnless(sys.platform in ("darwin", "linux"), "linked native profiler")
class Combined(Client):
    def build(self, language):
        sdk = self.run_op("sdk", language=language)
        helper = self.run_op("sdk", language="macos-unwind" if MAC else "linux-wall")
        source = "unwind.c" if MAC else "wall.c"
        # The fault is inside the disposable copy of the profiler, after
        # arming. Keep the same executable and work under both conditions.
        if MAC:
            before = "sample(data, self);"
            after = 'if (getenv("DROP")) data->error=KERN_FAILURE; else sample(data, self);'
        else:
            before = 'await_release("linux-wall-v1");'
            after = before + '\n    if (getenv("DROP")) { close(sink); sink = -1; return; }'
        self.assertEqual(helper["files"][source].count(before), 1)
        files = sdk["files"]
        files[source] = helper["files"][source].replace(before, after)
        if language == "rust":
            files["probe.rs"] = """
use std::io::Write;
fn mark(file:&str){
    let mut f=std::fs::OpenOptions::new().append(true).create(true).open(file).unwrap();
    writeln!(f,"{}",std::process::id()).unwrap();
}
#[unsafe(no_mangle)] #[inline(never)]
pub extern "C" fn measured(){
    mark("entries");
    let start=std::time::Instant::now();
    let mut n=0u64;
    while start.elapsed().as_millis()<600 {
        for _ in 0..250000 { n=std::hint::black_box(n.wrapping_add(1)); }
    }
}
""" + files["probe.rs"].replace("let checksum", 'mark("starts"); measured(); let checksum')
        else:
            name = "probe.c" if language == "c" else "probe.cpp"
            files[name] = """
#include <time.h>
#include <unistd.h>
#include <stdio.h>
static void mark(const char *path){
    FILE *f=fopen(path,"a");
    fprintf(f,"%d\\n",getpid());
    fclose(f);
}
#ifdef __cplusplus
extern "C"
#endif
__attribute__((noinline)) void measured(void) {
    mark("entries");
    clock_t start=clock();
    volatile unsigned n=0;
    while (clock()-start<CLOCKS_PER_SEC/2)
        for(int j=0;j<250000;j++) n=n+1;
}
""" + files[name].replace("int checksum", 'mark("starts"); measured(); int checksum')
        for name, contents in files.items():
            (self.root / name).write_text(contents)
        subprocess.run(helper["prepare"], check=True, cwd=self.root)
        obj = helper["prepare"][-1]
        flags = (
            ["-Cforce-frame-pointers=yes", "-Clink-arg=" + obj]
            if language == "rust"
            else ["-fno-omit-frame-pointer", obj]
        )
        if not MAC and language == "rust":
            flags.append("-Clink-arg=-lc")
        subprocess.run(
            [*sdk["build"], "-O" if language == "rust" else "-O2", *flags],
            check=True,
            cwd=self.root,
        )
        inputs = [*files, obj]
        if MAC:
            inputs.append("probe.dSYM/Contents/Resources/DWARF/probe")
        return dict(
            sdk["plan"],
            cwd=str(self.root),
            inputs=inputs,
            interval_ms=20,
            sources=["process", "sdk", "macos.unwind" if MAC else "linux.wall"],
        )

    def exercise(self, language):
        plan = self.build(language)
        pids = []
        for loss in (False, True):
            plan["env"] = {"DROP": "yes"} if loss else {}
            review = self.run_op("preview", plan=plan)
            self.assertTrue(review["admissible"])
            rid = self.run_op(
                "record", request="drop" if loss else "normal", plan=plan, preview=review
            )["id"]
            item = self.wait(rid)
            result = item["summary"]
            execution = result["execution"]
            pids.append(str(execution["pid"]))
            for path in ("starts", "entries"):
                self.assertEqual((self.root / path).read_text().splitlines(), pids)
            self.assertEqual(execution["exit_code"], 0)
            self.assertEqual(execution["stdout"], "1777\n")
            self.assertTrue(all(c["passed"] for c in result["checks"]))
            process, sdk, code = result["sources"]
            self.assertEqual(sdk["status"], "complete", sdk)
            # Preparing the full Rust DWARF image may take several periods
            # before release. Retain the delay and require a measured gap.
            if process["status"] == "partial":
                self.assertEqual(process["reason"], "sampling gap", process)
                self.assertEqual(process["coverage"], "partial")
                self.assertEqual(process["rejected"], 0)
                self.assertEqual(process["omitted_gaps"], 0)
                self.assertGreater(process["missed_intervals"], 0)
                period = plan["interval_ms"] * 1_000_000
                self.assertEqual(process["sampling_period_ns"], period)
                missed = 0
                for gap in process["gaps"]:
                    self.assertTrue(
                        0 <= gap["after_ns"] < gap["before_ns"] <= execution["duration_ns"]
                    )
                    self.assertEqual(
                        gap["missed"], (gap["before_ns"] - gap["after_ns"]) // period - 1
                    )
                    missed += gap["missed"]
                self.assertEqual(process["missed_intervals"], missed)
            else:
                self.assertEqual(process["status"], "complete", process)
            self.assertGreater(process["observations"], 2)
            events = self.run_op("query", id=rid, source="sdk")["rows"]
            self.assertEqual(
                [(r["target"], r["value"]) for r in events if r["name"] == "checksum"],
                [(execution["target"], 1777)],
            )
            samples = self.run_op("query", id=rid, source=code["id"], limit=1000)["rows"]
            if loss:
                self.assertEqual(item["status"], "partial", code)
                self.assertIn(code["status"], ("partial", "failed"))
                self.assertTrue(code["reason"])
                self.assertFalse(any(r["kind"] == "sample" for r in samples))
            else:
                self.assertEqual(code["status"], "complete", code)
                names = {
                    site["name"]
                    for row in samples
                    for frame in row.get("stack", [])
                    for site in [frame, *frame.get("inline_chain", [])]
                    if site.get("name")
                }
                self.assertTrue(
                    any(name.rsplit("::", 1)[-1] == "measured" for name in names), names
                )
            rows = self.run_op("query", id=rid, source="process", limit=1000)["rows"]
            self.assertEqual(len(rows), process["observations"])
            observed = {}
            for row in rows:
                self.assertEqual(row["target"], execution["target"])
                before, after = row["time_bounds"]
                if execution["released_ns"] <= before <= after <= execution["duration_ns"]:
                    observed.setdefault(after, set()).add(row["name"])
            self.assertGreaterEqual(
                sum({"cpu_time", "resident_memory"} <= names for names in observed.values()), 2
            )

    def test_c(self):
        self.exercise("c")

    def test_cpp(self):
        self.exercise("cpp")

    def test_rust(self):
        self.exercise("rust")


if __name__ == "__main__":
    unittest.main()
