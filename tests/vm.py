"""A blocked process exposes its own virtual and resident memory at each stage."""

import ctypes
import json
import mmap
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from workspace import Client

LINUX = sys.platform == "linux"
MAC = sys.platform == "darwin"
SIZE = 8 << 20


def mach_memory():
    # Own task only. task_info lengths count 32-bit natural_t words.
    libc = ctypes.CDLL(None)
    task = ctypes.c_uint32.in_dll(libc, "mach_task_self_")

    def read(flavor, record):
        words = ctypes.sizeof(record) // 4
        count = ctypes.c_uint32(words)
        result = libc.task_info(task, flavor, record, ctypes.byref(count))
        if result or count.value != words:
            raise RuntimeError(f"task_info({flavor}) returned {result} and {count.value} words")
        return record

    vm = read(22, (ctypes.c_uint64 * 42)())  # TASK_VM_INFO through revision 3
    events = read(2, (ctypes.c_uint32 * 8)())  # TASK_EVENTS_INFO
    # Offsets in mach/task_info.h. Two int32 fields share the slot before resident_size.
    return dict(
        virtual_memory=vm[0],
        working=vm[2],
        physical_footprint=vm[18],
        lifetime_peak_footprint=vm[21],
        page_faults=events[0],
        pageins=events[1],
        cow_faults=events[2],
    )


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
        elif MAC:
            actual = mach_memory()
            if stage != "released":
                actual["private"] = ctypes.addressof(ctypes.c_char.from_buffer(region))
            if stage == "shared":
                actual["aliases"] = [
                    ctypes.addressof(ctypes.c_char.from_buffer(m)) for m in (shared, alias)
                ]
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
        if os.name == "posix":
            region = mmap.mmap(
                -1, 2 * SIZE, flags=mmap.MAP_PRIVATE, prot=mmap.PROT_READ | mmap.PROT_WRITE
            )
        else:
            kernel = ctypes.WinDLL("kernel32", use_last_error=True)
            kernel.VirtualAlloc.restype = ctypes.c_void_p
            base = kernel.VirtualAlloc(None, 2 * SIZE, 0x2000, 4)  # MEM_RESERVE
            assert base
        stop("reserved")
        if os.name == "nt":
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
        if os.name == "posix":
            region.close()
        else:
            assert kernel.VirtualFree(ctypes.c_void_p(base), 0, 0x8000)  # MEM_RELEASE
        stop("released")


@unittest.skipUnless(sys.platform in ("linux", "win32", "darwin"), "Linux, Windows or macOS")
class VirtualMemory(Client):
    def check_macos(self, rows, data):
        self.assertNotIn("vm_incomplete", rows)
        host = rows["host_vm"]
        self.assertEqual(host["scope"], "system")
        self.assertEqual(host["page_size"], mmap.PAGESIZE)
        self.assertEqual(host["physical_memory"], os.sysconf("SC_PHYS_PAGES") * mmap.PAGESIZE)
        self.assertEqual(host["units"]["active_pages"], "pages")
        self.assertEqual(host["units"]["swap_used"], "bytes")
        self.assertEqual(host["units"]["pressure_level_raw"], "level")
        self.assertEqual(
            rows["lifetime_peak_footprint"]["window"], "process lifetime through this read"
        )
        for name in (
            "virtual_memory",
            "resident_memory",
            "physical_footprint",
            "lifetime_peak_footprint",
        ):
            self.assertEqual(rows[name]["scope"], "process")
            self.assertEqual(rows[name]["unit"], "bytes")
            self.assertEqual(rows[name]["quantity"], "gauge")
            if name != "resident_memory":
                self.assertAlmostEqual(rows[name]["value"], data[name], delta=1 << 20)
        for name in ("page_faults", "pageins", "cow_faults"):
            self.assertEqual(rows[name]["quantity"], "cumulative")
            # Printing the checkpoint and blocking can fault a few pages.
            self.assertAlmostEqual(rows[name]["value"], data[name], delta=64)

        def mapping(address):
            return next(
                r
                for r in rows["vm_regions"]["regions"]
                if r["address"] <= address < r["address"] + r["size_bytes"]
            )

        if "private" in data:
            private = mapping(data["private"])
            self.assertGreaterEqual(private["size_bytes"], 2 * SIZE)
            touched = 0 if data["stage"] == "reserved" else SIZE
            self.assertAlmostEqual(
                private["private_resident_pages"] * mmap.PAGESIZE, touched, delta=1 << 20
            )
        if "aliases" in data:
            first, second = map(mapping, data["aliases"])
            self.assertNotEqual(first["address"], second["address"])
            self.assertGreater(first["object_id"], 0)
            self.assertEqual(first["object_id"], second["object_id"])
            for alias in (first, second):
                self.assertEqual(alias["offset_bytes"], 0)
                self.assertGreater(alias["shared_resident_pages"] * mmap.PAGESIZE, SIZE * 0.8)

    def test_memory_scopes_on_a_blocked_target(self):
        source = {"linux": "linux.vm", "darwin": "macos.vm", "win32": "windows.vm"}[sys.platform]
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
                    elif MAC:
                        self.check_macos(observed, data)
                        resident = observed["resident_memory"]["value"]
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
        elif MAC:

            def footprint(snapshot):
                return snapshot["physical_footprint"]["value"]

            self.assertGreater(footprint(touched) - footprint(reserved), SIZE * 0.8)
            self.assertGreater(
                shared["virtual_memory"]["value"] - touched["virtual_memory"]["value"], SIZE * 1.8
            )
            self.assertGreater(
                reserved["virtual_memory"]["value"] - released["virtual_memory"]["value"],
                SIZE * 1.8,
            )
            # Two mappings describe the same file pages, not two private allocations.
            self.assertLess(footprint(shared) - footprint(touched), SIZE * 0.2)
            self.assertGreater(footprint(touched) - footprint(released), SIZE * 0.8)
            self.assertGreaterEqual(
                released["lifetime_peak_footprint"]["value"], footprint(touched)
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
