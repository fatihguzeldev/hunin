"""An independent witness for snapshots, including one delayed delivery."""

import json
import os
from pathlib import Path
import sys
import threading
import time

deadline = time.monotonic() + 30
rounds = []
stopped = False
ids = []
ready = threading.Barrier(3)


def blocked():
    ids.append(threading.get_native_id())
    ready.wait()
    while not stopped:
        time.sleep(0.08)


def observe(name, _args):
    if name != "sys._current_frames":
        return
    rounds.append(time.monotonic_ns())
    if Path("hold").exists():
        Path("paused").touch()
        while Path("hold").exists() and time.monotonic() < deadline:
            time.sleep(0.01)


sys.addaudithook(observe)
threads = [threading.Thread(target=blocked) for _ in range(2)]
for thread in threads:
    thread.start()
ready.wait()
Path("ready").write_text(json.dumps(ids))
while not Path("release").exists() and time.monotonic() < deadline:
    time.sleep(0.01)
stopped = True
for thread in threads:
    thread.join()
# Keep a separate copy in the workload's directory for the test oracle.
# A concurrent write can only affect the final, out-of-window sample.
lines = Path(os.environ["HUNIN_STREAM"]).read_bytes().split(b"\n")
Path("witness").write_bytes(b"\n".join(lines[:-1]))
Path("rounds").write_text(json.dumps(rounds))
