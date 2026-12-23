"""Collect the interpreter's cProfile aggregates and preserve the target's SystemExit."""

import cProfile
import os
from pathlib import Path
import runpy
import sys

pid = os.getpid()
output = Path(__file__).resolve().with_name("aggregate.prof")
script = Path(sys.argv[1]).resolve()
sys.argv = sys.argv[1:]
sys.path[0] = str(script.parent)
profiler = cProfile.Profile()
try:
    profiler.runcall(runpy.run_path, str(script), run_name="__main__")
finally:
    if os.getpid() == pid:
        profiler.dump_stats(str(output))
