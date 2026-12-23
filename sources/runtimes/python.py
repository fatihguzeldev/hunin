"""Prepared script entry. Only the selected application thread is profiled for exact calls."""

import json
import os
import runpy
import sys
import threading
import time
from pathlib import Path

script = Path(sys.argv[1]).resolve()
sys.argv = sys.argv[1:]
sys.path[0] = str(script.parent)
sink = open(os.environ["HUNIN_STREAM"], "a", encoding="utf8", buffering=1)
ready = Path(os.environ["HUNIN_READY"])
release = Path(os.environ["HUNIN_GO"])
name = os.environ["HUNIN_FUNCTION"]
period = int(os.environ["HUNIN_INTERVAL_MS"]) / 1000
stop = threading.Event()
calls = 0
locations = {}


def count(frame, event, arg):
    global calls
    if event == "call" and frame.f_code.co_name == name:
        calls += 1
        key = (frame.f_code.co_filename, frame.f_code.co_firstlineno)
        locations[key] = locations.get(key, 0) + 1


def emit(**row):
    sink.write(json.dumps(dict(row, pid=os.getpid())) + "\n")


def sample():
    while not stop.wait(period):
        stamp = time.monotonic_ns()
        for worker, frame in sys._current_frames().items():
            if worker == threading.get_ident():
                continue
            frames = []
            while frame is not None and len(frames) < 512:
                code = frame.f_code
                frames.append(dict(name=code.co_name, file=code.co_filename, line=frame.f_lineno))
                frame = frame.f_back
            emit(
                name="wall",
                kind="sample",
                unit="count",
                value=1,
                worker=str(worker),
                source_ns=stamp,
                stack=frames[::-1],
                truncated=frame is not None,
            )


if name:
    if sys.getprofile() is not None:
        raise RuntimeError("existing Python profiler")
    sys.setprofile(count)
else:
    if not hasattr(sys, "_current_frames"):
        raise RuntimeError("Python thread stack access unavailable")
    sampler = threading.Thread(target=sample, daemon=True)

deadline = time.monotonic() + int(os.environ["HUNIN_PREPARATION_MS"]) / 1000
ready.write_text(sys.version)
while not (release.is_file() and release.read_bytes() == b"release"):
    if time.monotonic() >= deadline or not ready.exists():
        raise RuntimeError("coordinator gone")
    time.sleep(0.001)

if not name:
    sampler.start()
begin = time.monotonic_ns()
calls = 0
locations.clear()
completed = False
try:
    runpy.run_path(str(script), run_name="__main__")
    completed = True
finally:
    end = time.monotonic_ns()
    if name:
        valid = sys.getprofile() is count
        sys.setprofile(None)
        emit(
            kind="total", name=name, value=calls, unit="calls",
            start_source_ns=begin, end_source_ns=end, worker=str(threading.get_ident()),
            locations=[dict(file=f, line=n, calls=c) for (f, n), c in locations.items()],
            complete=completed and valid,
        )
    else:
        stop.set()
        sampler.join()
    sink.close()
