"""A blocked process exposes its own virtual and resident memory at each stage."""

import ctypes
import json
import mmap
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from workspace import Client

LINUX = sys.platform == "linux"
SIZE = 8 << 20


def child():
    def stop(stage):
        if LINUX:
            size = Path("/proc/self/statm").read_text().split()[0]
            rss = next(
                line.split()[1]
                for line in Path("/proc/self/smaps_rollup").read_text().splitlines()
                if line.startswith("Rss:")
            )
            actual = {"virtual": int(size) * mmap.PAGESIZE, "working": int(rss) * 1024}
        else:

            class Memory(ctypes.Structure):
                _fields_ = [
                    ("cb", ctypes.c_uint32),
                    ("faults", ctypes.c_uint32),
                    ("fields", ctypes.c_size_t * 9),
                ]

            info = Memory()
            info.cb = ctypes.sizeof(info)
            assert ctypes.windll.psapi.GetProcessMemoryInfo(
                ctypes.c_void_p(-1), ctypes.byref(info), info.cb
            )
            actual = {"working": info.fields[1], "private": info.fields[8]}
        print(json.dumps({"stage": stage, **actual}), flush=True)
        if not sys.stdin.readline():
            raise SystemExit(1)

    with tempfile.TemporaryFile() as file:
        file.truncate(SIZE)
        if LINUX:
            region = mmap.mmap(
                -1, 2 * SIZE, flags=mmap.MAP_PRIVATE, prot=mmap.PROT_READ | mmap.PROT_WRITE
            )
        else:
            kernel = ctypes.WinDLL("kernel32", use_last_error=True)
            kernel.VirtualAlloc.restype = ctypes.c_void_p
            base = kernel.VirtualAlloc(None, 2 * SIZE, 0x2000, 4)  # MEM_RESERVE
            assert base
        stop("reserved")
        if not LINUX:
            assert kernel.VirtualAlloc(ctypes.c_void_p(base), SIZE, 0x1000, 4) == base  # MEM_COMMIT
            region = (ctypes.c_ubyte * SIZE).from_address(base)
        for i in range(0, SIZE, mmap.PAGESIZE):
            region[i] = 5
        stop("touched")
        with mmap.mmap(file.fileno(), SIZE) as shared, mmap.mmap(file.fileno(), SIZE) as alias:
            for i in range(0, SIZE, mmap.PAGESIZE):
                shared[i] = 7
                assert alias[i] == 7
            stop("shared")
        if LINUX:
            region.close()
        else:
            assert kernel.VirtualFree(ctypes.c_void_p(base), 0, 0x8000)  # MEM_RELEASE
        stop("released")


@unittest.skipUnless(sys.platform in ("linux", "win32"), "Linux or Windows")
class VirtualMemory(Client):
    def test_memory_scopes_on_a_blocked_target(self):
        source = "linux.vm" if LINUX else "windows.vm"
        program = [sys.executable, str(Path(__file__).resolve()), "child"]
        with subprocess.Popen(
            program, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
        ) as worker:
            snapshots = []
            try:
                for stage in ("reserved", "touched", "shared", "released"):
                    data = json.loads(worker.stdout.readline())
                    self.assertEqual(data["stage"], stage)
                    plan = {
                        "sources": [source],
                        "pid": worker.pid,
                        "duration_ms": 100,
                        "interval_ms": 100,
                    }
                    rid = self.run_op("record", plan=plan, request=stage)["id"]
                    result = self.wait(rid)
                    rows = self.run_op("query", id=rid, source=source)["rows"]
                    self.assertTrue(rows, result["summary"])
                    for row in rows:
                        if row["scope"] == "system":
                            self.assertNotIn("pid", row)
                            self.assertEqual(row["host_id"], row["target"])
                        else:
                            self.assertEqual(row["pid"], worker.pid)
                    observed = {r["name"]: r for r in rows}
                    if LINUX:
                        self.assertIn(
                            "resident_breakdown",
                            observed,
                            [(r.get("provider"), r.get("reason")) for r in rows],
                        )
                        self.assertEqual(observed["virtual_memory"]["value"], data["virtual"])
                        resident = observed["resident_breakdown"]["native"]["Rss"]
                        self.assertGreater(observed["host_vm"]["native"]["MemTotal"], 0)
                        self.assertEqual(
                            observed["host_vm"]["units"]["native"]["MemTotal"], "bytes"
                        )
                        if "memory_pressure" in observed:
                            self.assertGreaterEqual(
                                observed["memory_pressure"]["native"]["some"]["total"], 0
                            )
                        else:
                            self.assertTrue(
                                any(
                                    r["provider"] == "/proc/pressure/memory" and r["reason"]
                                    for r in rows
                                )
                            )
                    else:
                        self.assertEqual(observed["memory_peaks"]["window"], "process lifetime")
                        self.assertGreater(observed["host_vm"]["page_size"], 0)
                        self.assertEqual(observed["host_vm"]["units"]["commit_total"], "pages")
                        resident = observed["virtual_memory"]["working_set"]
                        self.assertAlmostEqual(
                            observed["virtual_memory"]["private_commit"],
                            data["private"],
                            delta=2 << 20,
                        )
                    self.assertAlmostEqual(resident, data["working"], delta=2 << 20)
                    self.assertTrue(observed["vm_regions"]["complete"])
                    snapshots.append(observed)
                    worker.stdin.write("next\n")
                    worker.stdin.flush()
            finally:
                worker.stdin.close()
                if worker.poll() is None:
                    worker.wait(timeout=10)
        self.assertEqual(worker.returncode, 0)
        reserved, touched, shared, released = snapshots
        if LINUX:

            def rss(s):
                return s["resident_breakdown"]["native"]

            self.assertGreater(rss(touched)["Rss"] - rss(reserved)["Rss"], SIZE * 0.8)
            self.assertGreater(rss(shared)["Rss"] - rss(touched)["Rss"], SIZE * 1.8)
            self.assertGreater(rss(shared)["Pss"] - rss(touched)["Pss"], SIZE * 0.8)
            self.assertLess(rss(shared)["Pss"] - rss(touched)["Pss"], SIZE * 1.2)
            self.assertLess(rss(released)["Rss"], rss(touched)["Rss"])
            self.assertGreater(
                shared["vm_regions"]["shared_mapping_bytes"],
                touched["vm_regions"]["shared_mapping_bytes"],
            )
        else:
            self.assertGreater(
                touched["virtual_memory"]["private_commit"],
                reserved["virtual_memory"]["private_commit"] + SIZE * 0.8,
            )
            self.assertLess(
                released["virtual_memory"]["private_commit"],
                touched["virtual_memory"]["private_commit"],
            )
            self.assertGreater(
                shared["vm_regions"]["observed_mapped_bytes"],
                touched["vm_regions"]["observed_mapped_bytes"],
            )


if __name__ == "__main__":
    if sys.argv[1:] == ["child"]:
        child()
    else:
        unittest.main()
