import json
import os
import runpy
import sys
from hunin import Hunin


def gate(label, expected):
    print(label, os.environ["HUNIN_CONTROL_TOKEN"], flush=True)
    if sys.stdin.readline().strip() != expected:
        raise ValueError("invalid work gate")


project = sys.argv[1] == "--project"
if project:
    del sys.argv[1]
probe, report = sys.argv[1:]
implementation = os.environ.get("HUNIN_PYTHON_IMPLEMENTATION")
if implementation and implementation != sys.implementation.name:
    raise RuntimeError("selected Python runtime does not match interpreter")
sampler = None
if os.environ.get("HUNIN_STACK_SAMPLING") == "1":
    sampler = runpy.run_path(os.path.join(os.path.dirname(__file__), "sample.py"))["Sampler"]()
gate("HUNIN_READY", "HUNIN_GO")
sys.path.insert(0, os.path.dirname(probe))
if project:
    verify = runpy.run_path(os.path.join(os.path.dirname(__file__), "hunin-project.py"))["verify"]
run = runpy.run_path(probe)["run"]
if project:
    verify(required=False)
if sampler:
    result = sampler.invoke(run, Hunin)
    sampler.export()
else:
    recorder = Hunin()
    result = recorder.finish(run(recorder))
if project:
    verify(required=True)
with open(report, "x", encoding="utf-8") as stream:
    json.dump(result, stream, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT")
