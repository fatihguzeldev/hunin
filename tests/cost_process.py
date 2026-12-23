"""Bounded host observations of one owned workload or capture worker tree."""

import ctypes
import os
import sys
import time
from contextlib import contextmanager
from pathlib import Path
from threading import Event, Thread

MAX_PROCESSES = 256


def _linux(pid):
    directory = Path("/proc") / str(pid)

    def stat():
        # After the closing ')' the first field is number 3 (state).
        return (directory / "stat").read_bytes().rsplit(b")", 1)[1].split()

    fields = stat()
    hz = os.sysconf("SC_CLK_TCK")
    cpu = (int(fields[11]) + int(fields[12])) * 10**9 // hz
    usage = dict(start=int(fields[19]), cpu_ns=cpu, ticks_per_second=hz)
    for line in (directory / "status").read_bytes().splitlines():
        if line.startswith(b"VmHWM:"):
            usage["peak_rss_bytes"] = int(line.split()[1]) * 1024
    children = set()
    # Each thread has its own child list. Threads may exit mid-read.
    for task in (directory / "task").iterdir():
        try:
            children.update(map(int, (task / "children").read_bytes().split()))
        except FileNotFoundError:
            if task.exists():
                usage["child_list_unavailable"] = True
        if len(children) >= MAX_PROCESSES:
            break
    if stat()[19] != fields[19]:
        raise ProcessLookupError
    return usage, children


def _mac_reader():
    lib = ctypes.CDLL(None)
    timebase = (ctypes.c_uint32 * 2)()
    if lib.mach_timebase_info(timebase) or not timebase[1]:
        raise RuntimeError("mach timebase unavailable")

    # Darwin sys/resource.h, rusage_info_v4. All fields following the UUID
    # are 64 bit. The lifetime physical footprint is in bytes. Only the
    # CPU times here need conversion using the mach timebase.
    class Usage(ctypes.Structure):
        _fields_ = [
            ("uuid", ctypes.c_uint8 * 16),
            ("user", ctypes.c_uint64),
            ("system", ctypes.c_uint64),
            ("wakeups_to_footprint", ctypes.c_uint64 * 6),
            ("start", ctypes.c_uint64),
            ("exit_to_logical_writes", ctypes.c_uint64 * 19),
            ("peak_footprint", ctypes.c_uint64),
            ("instructions_to_runnable", ctypes.c_uint64 * 6),
        ]

    def read(pid):
        info = Usage()
        if lib.proc_pid_rusage(pid, 4, ctypes.byref(info)):
            raise ProcessLookupError
        children = (ctypes.c_int * MAX_PROCESSES)()
        # The buffer size is in bytes. The return value counts PIDs.
        count = lib.proc_listchildpids(pid, children, ctypes.sizeof(children))
        cpu = (info.user + info.system) * timebase[0] // timebase[1]
        usage = dict(start=info.start, cpu_ns=cpu, peak_footprint_bytes=info.peak_footprint)
        if count < 0:
            usage["child_list_unavailable"] = True
        return usage, children[: max(count, 0)]

    return read


@contextmanager
def observe_pid(pid, period_ms=40):
    """Sample live process counters. Never infer a sum of concurrent peaks."""
    read = _mac_reader() if sys.platform == "darwin" else _linux
    report = dict(
        pid=pid,
        period_ms=period_ms,
        processes=[],
        scope=(
            "last observed per-process CPU (ns, excludes children) and peak. "
            "Short-lived or detached descendants and final drain may be missed."
        ),
        memory=(
            "proc_pid_rusage lifetime maximum physical footprint"
            if sys.platform == "darwin"
            else "procfs VmHWM current executable image peak RSS (approximate)"
        ),
    )
    if not pid:
        report["unavailable"] = "no live worker PID"
        yield report
        return
    seen = {}
    stop = Event()

    def poll():
        begin = time.thread_time_ns()
        try:
            while not stop.is_set():
                queue = [(pid, None)]
                visited = set()
                while queue:
                    current, parent = queue.pop()
                    if current in visited:
                        continue
                    visited.add(current)
                    try:
                        counter, children = read(current)
                    except OSError:
                        if current == pid:
                            return
                        continue
                    when = time.monotonic_ns()
                    record = seen.get(current)
                    if record is None:
                        if len(seen) >= MAX_PROCESSES:
                            report["truncated"] = True
                            return
                        record = seen[current] = dict(
                            pid=current, parent=parent, first_ns=when, samples=0
                        )
                    elif record["start"] != counter["start"]:
                        report["reused_pid"] = current
                        return
                    record.update(counter, last_ns=when, samples=record["samples"] + 1)
                    if len(children) >= MAX_PROCESSES:
                        report["truncated"] = True
                        return
                    queue.extend((child, current) for child in children if child > 0)
                stop.wait(period_ms / 1000)
        except Exception as error:
            report["error"] = str(error)
        finally:
            report["sampler_cpu_ns"] = time.thread_time_ns() - begin

    watcher = Thread(target=poll)
    watcher.start()
    try:
        yield report
    finally:
        stop.set()
        watcher.join()
        report["processes"] = list(seen.values())
        if not seen:
            report["unavailable"] = "process ended or unavailable before first snapshot"
