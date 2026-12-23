"""Trace live Python allocations and generation collections for one script."""

import gc
import json
import os
import runpy
import sys
import threading
import time
import tracemalloc
from pathlib import Path

import _hunin_gate as gate

script = Path(sys.argv[1]).resolve()
sys.argv = sys.argv[1:]
sys.path[0] = str(script.parent)
sink = open(os.environ["HUNIN_STREAM"], "a", encoding="utf8", buffering=1)
collections = {}
monitor_at_gc = False


def emit(kind, name, value, unit, *, observed_ns=None, **fields):
    if observed_ns is None:
        observed_ns = time.monotonic_ns()
    row = dict(kind=kind, name=name, value=value, unit=unit, pid=os.getpid(),
               source_ns=observed_ns, scope="python_interpreter", **fields)
    sink.write(json.dumps(row) + "\n")


def collection(phase, details):
    now = time.monotonic_ns()
    worker = str(threading.get_ident())
    if phase == "start":
        collections[worker] = now
    elif worker in collections:
        start = collections.pop(worker)
        reading = tracemalloc.get_traced_memory() if monitor_at_gc and tracemalloc.is_tracing() else None
        if reading:
            observed_ns = time.monotonic_ns()
        emit("value", "gc_duration", now - start, "ns", worker=worker,
             observed_ns=now, begin_source_ns=start, end_source_ns=now, **details)
        if reading:
            live, peak = reading
            emit("gauge", "traced_live", live, "bytes", phase="after_gc", observed_ns=observed_ns)
            emit("gauge", "traced_peak", peak, "bytes", phase="after_gc", observed_ns=observed_ns)


if tracemalloc.is_tracing():
    gate.unavailable("python.memory", "existing tracemalloc session")
tracemalloc.start(16)
gc.callbacks.append(collection)
gate.wait()

emit("gauge", "traced_live", tracemalloc.get_traced_memory()[0], "bytes")
tracemalloc.reset_peak()
monitor_at_gc = os.environ.get("HUNIN_MEMORY_AT_GC") == "1"
complete = False
try:
    runpy.run_path(str(script), run_name="__main__")
    complete = True
finally:
    monitor_at_gc = False
    valid = tracemalloc.is_tracing() and collection in gc.callbacks
    if collection in gc.callbacks:
        gc.callbacks.remove(collection)
    if valid:
        live, peak = tracemalloc.get_traced_memory()
        snapshot = tracemalloc.take_snapshot()
        tracemalloc.stop()
        emit("gauge", "traced_live", live, "bytes")
        emit("gauge", "traced_peak", peak, "bytes")
        by_site = snapshot.statistics("traceback")
        for stat in by_site[:4096]:
            frames = [dict(file=f.filename, line=f.lineno) for f in stat.traceback]
            emit("sample", "live_allocations", stat.size, "bytes", stack=frames,
                 blocks=stat.count, depth_limit=16, snapshot="exit")
        emit("event", "memory_end", len(by_site), "sites", complete=complete,
             dropped=max(0, len(by_site) - 4096))
    else:
        emit("event", "memory_end", None, "", complete=False)
    sink.close()
