"""Collect the interpreter's cProfile aggregates and preserve the target's SystemExit."""

import cProfile
import os
from pathlib import Path
import runpy
import sys

import _hunin_gate as gate

pid = os.getpid()
output = Path(__file__).resolve().with_name("aggregate.prof")
script = Path(sys.argv[1]).resolve()
sys.argv = sys.argv[1:]
sys.path[0] = str(script.parent)
if sys.getprofile() is not None:
    gate.unavailable("python.cprofile", "existing Python profiler")
profiler = cProfile.Profile()
profiler.enable()
gate.wait()
# Release the setup statistics while leaving the active hook in place.
profiler.clear()
try:
    runpy.run_path(str(script), run_name="__main__")
finally:
    if os.getpid() == pid:
        profiler.disable()
        profiler.dump_stats(str(output))
