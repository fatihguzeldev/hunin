"""The prepared interpreter cannot enter the target until the owner releases it."""

import os
import runpy
import sys
import time
from pathlib import Path

deadline = time.monotonic() + int(os.environ["HUNIN_PREPARATION_MS"]) / 1000


def wait(message=sys.version):
    ready = Path(os.environ["HUNIN_READY"])
    release = Path(os.environ["HUNIN_GO"])
    if release.exists():
        raise RuntimeError("stale recording gate")
    with ready.open("x", encoding="utf8") as flag:
        flag.write(message)
    while time.monotonic() < deadline and ready.exists():
        if release.is_file() and release.read_bytes() == b"release":
            return
        time.sleep(0.001)
    raise RuntimeError("preparation expired")


def unavailable(source, reason):
    # Use this only before acquiring the hook or after undoing our changes.
    if os.environ.get("HUNIN_OPTIONAL") != source:
        raise RuntimeError(reason)
    wait(f"!{source} {reason}\n")
    runpy.run_path(str(Path(sys.argv[0]).resolve()), run_name="__main__")
    raise SystemExit(0)
