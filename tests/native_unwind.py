"""Exercise optimized native frames, thread separation and independent symbols."""

import hashlib
from pathlib import Path
import subprocess
import unittest

from workspace import Client

FIXTURE = Path(__file__).with_name("fixtures") / "unwind.c"


class Unwind(Client):
    def run_tool(self, *args):
        return subprocess.check_output(args, cwd=self.root, text=True)

    def build(self, language):
        flags = ["-O3", "-g", "-fomit-frame-pointer", "-fasynchronous-unwind-tables"]
        lib = self.root / "libhot.so"
        self.run_tool("cc", *flags, "-shared", "-fPIC", "-pthread", FIXTURE, "-o", lib)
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
            self.run_tool(
                "cc" if language == "c" else "c++",
                *flags,
                main,
                "-L.",
                "-lhot",
                "-Wl,-rpath," + str(self.root),
                "-o",
                exe,
            )
        return exe, lib

    def exercise(self, language):
        exe, lib = self.build(language)
        libc = next(
            line.split("=>")[1].strip().split()[0]
            for line in self.run_tool("ldd", exe).splitlines()
            if "libc.so." in line
        )
        src = "linux.unwind"
        plan = dict(
            argv=[str(exe)],
            cwd=str(self.root),
            sources=[src],
            inputs=[str(lib), libc],
            interval_ms=25,
            checks={"exit_code": 0, "stdout": "1777\n"},
        )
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
            self.assertIn(frame["build"], self.run_tool("readelf", "-n", path))
            addr = hex(frame["virtual_address"])
            independent = self.run_tool("addr2line", "-f", "-C", "-i", "-e", path, addr)
            self.assertIn(expected, independent)
            self.assertIn(":" + str(frame["line"]), independent)

    def test_c(self):
        self.exercise("c")

    def test_cpp(self):
        self.exercise("cpp")

    def test_rust(self):
        self.exercise("rust")


if __name__ == "__main__":
    unittest.main()
