"""Independent, append-only application observations for one Hunin recording."""

import itertools
import json
import os
import threading
import time

_sequence = itertools.count(1)
_lock = threading.Lock()


def observe(kind, name, value=None, unit="", operation=None):
    path = os.getenv("HUNIN_SDK")
    if path is None:
        return
    with _lock, open(path, "a", encoding="utf8") as stream:
        event = dict(
            kind=kind,
            name=name,
            value=value,
            unit=unit,
            operation=operation,
            sequence=next(_sequence),
            pid=os.getpid(),
            worker=str(threading.get_ident()),
            unix_ns=time.time_ns(),
        )
        stream.write(json.dumps(event, allow_nan=False) + "\n")
