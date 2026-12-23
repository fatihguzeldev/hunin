"""Independent, append-only application observations for one Hunin recording."""

import itertools
import json
import os
import threading
import time
import uuid

_writers = threading.local()
_lock = threading.Lock()


def observe(kind, name, value=None, unit="", operation=None, *, fields=None, links=None, task=None):
    path = os.getenv("HUNIN_SDK")
    if path is None:
        return
    if not hasattr(_writers, "producer"):
        _writers.producer = uuid.uuid4().hex
        _writers.sequence = itertools.count(1)
    with _lock, open(path, "a", encoding="utf8") as stream:
        event = dict(
            kind=kind,
            name=name,
            value=value,
            unit=unit,
            operation=operation,
            producer=_writers.producer,
            sequence=next(_writers.sequence),
            pid=os.getpid(),
            worker=str(threading.get_ident()),
            source_ns=time.monotonic_ns(),
            clock="time.monotonic_ns",
            unix_ns=time.time_ns(),
        )
        if fields is not None:
            event["fields"] = fields
        if links is not None:
            event["links"] = links
        if task is not None:
            event["task"] = task
        stream.write(json.dumps(event, allow_nan=False) + "\n")
