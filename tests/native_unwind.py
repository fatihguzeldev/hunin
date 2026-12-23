"""Exercise optimized native frames, thread separation and independent symbols."""

import hashlib
import subprocess
import sys
import unittest
from pathlib import Path

from workspace import Client

MAC = sys.platform == "darwin"
FIXTURE = Path(__file__).with_name("fixtures") / "unwind.c"


class Unwind(Client):
    def run_tool(self, *args):
        return subprocess.check_output(args, cwd=self.root, text=True)

    def build(self, language):
        flags = ["-O3", "-g", "-fomit-frame-pointer", "-fasynchronous-unwind-tables"]
        lib = self.root / ("libhot.dylib" if MAC else "libhot.so")
        self.run_tool("cc", *flags, "-fPIC", "-c", FIXTURE, "-o", "hot.o")
        shared = ["-dynamiclib", "-Wl,-install_name,@rpath/libhot.dylib"] if MAC else ["-shared"]
        self.run_tool("cc", *shared, "-pthread", "hot.o", "-o", lib)
        if MAC:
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
                *(["-Clink-arg=unwind.o"] if MAC else []),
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
            self.run_tool(compiler, *flags, "-c", main, "-o", "main.o")
            self.run_tool(
                compiler,
                "main.o",
                *(["unwind.o"] if MAC else []),
                "-L.",
                "-lhot",
                "-Wl,-rpath," + str(self.root),
                "-o",
                exe,
            )
        if MAC:
            self.run_tool("dsymutil", lib)
            if language != "rust":
                self.run_tool("dsymutil", exe)
        return exe, lib

    def debug(self, path):
        return self.root / (path.name + ".dSYM") / "Contents/Resources/DWARF" / path.name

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

    def test_c(self):
        self.exercise("c")

    def test_cpp(self):
        self.exercise("cpp")

    def test_rust(self):
        self.exercise("rust")


if __name__ == "__main__":
    unittest.main()
