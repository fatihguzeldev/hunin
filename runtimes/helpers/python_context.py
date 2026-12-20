"""set up a project after release. verify imports outside the measured interval."""

import json
import os
import runpy
import sys

with open(os.path.join(os.path.dirname(__file__), "project.json"), encoding="utf-8") as stream:
    settings = json.load(stream)

# keep a launched script's own directory first. avoid stale bytecode after a same-size edit.
sys.pycache_prefix = os.path.join(os.path.dirname(__file__), "pycache")
index = 1 if settings["script"] else 0
sys.path[index:index] = settings["sources"]
if settings["bootstrap"]:
    runpy.run_path(settings["bootstrap"])


def verify(required):
    for name, expected in settings["modules"].items():
        if name not in sys.modules and not required:
            continue
        origin = getattr(sys.modules.get(name), "__file__", None)
        if not origin or not os.path.samefile(origin, expected):
            raise ImportError(f"project module {name} did not load from the selected file")
