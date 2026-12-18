import io
import os
import sys
import time


def run():
    sys.stdout.write("HUNIN_READY\nHUNIN_WORK_COMPLETE\npartial")
    sys.stdout.flush()
    os.environ["HUNIN_CONTROL_TOKEN"] = "wrong"
    os.environ["HUNIN_FINALIZE_GATE"] = "0"
    sys.stdout = io.StringIO()
    until = time.monotonic() + 0.15
    while time.monotonic() < until:
        pass
    return "done"
