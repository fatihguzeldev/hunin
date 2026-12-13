import json
import os
import runpy
import sys
from hunin import Hunin


def gate(label, expected):
    print(label, os.environ["HUNIN_CONTROL_TOKEN"], flush=True)
    if sys.stdin.readline().strip() != expected:
        raise ValueError("invalid work gate")


probe, report = sys.argv[1:]
gate("HUNIN_READY", "HUNIN_GO")
sys.path.insert(0, os.path.dirname(probe))
run = runpy.run_path(probe)["run"]
recorder = Hunin()
result = recorder.finish(run(recorder))
with open(report, "x") as stream:
    json.dump(result, stream, allow_nan=False)
gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT")
