import os
import runpy
import sys
from hunin import Hunin


def run():
    path = os.environ["HUNIN_PROBE_PATH"]
    sys.path.insert(0, os.path.dirname(path))
    probe = runpy.run_path(path)["run"]
    h = Hunin()
    return h.finish(probe(h))
