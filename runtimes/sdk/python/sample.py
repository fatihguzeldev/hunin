"""Wall-clock observations across interpreter threads, including blocked work."""

import json
import os
import sys
import threading


if (
    sys.implementation.name not in ("cpython", "pypy")
    or sys.implementation.name != os.environ["HUNIN_STACK_RUNTIME"]
    or not hasattr(sys, "_current_frames")
):
    raise RuntimeError("selected Python runtime does not match wall sampler")


class Sampler:
    def __init__(self):
        self.report = os.environ["HUNIN_STACK_REPORT"]
        self.stopped = threading.Event()
        self.worker = threading.Thread(target=self._poll, daemon=True)
        self.stacks = {}
        # allow for the outer document and for the final count on every row.
        self.remaining = 4 * 1024 * 1024 - 256
        self.ticks = self.lost = self.truncated = 0

    def _observe(self, frame):
        key = []
        while frame is not None and frame.f_code is not Sampler.invoke.__code__ and len(key) < 32:
            code = frame.f_code
            key.append((code.co_name, code.co_filename, frame.f_lineno))
            frame = frame.f_back
        if not key:
            self.lost += 1
            return
        key = tuple(key)
        if key not in self.stacks:
            if len(self.stacks) >= 4096 or any(
                not name
                or not path
                or not line
                or line < 0
                or len(name) > 4096
                or len(path) > 4096
                or len(name.encode()) > 4096
                or len(path.encode()) > 4096
                for name, path, line in key
            ):
                self.lost += 1
                return
            frames = [{"function": name, "file": path, "line": line} for name, path, line in key]
            size = len(json.dumps(frames, ensure_ascii=False).encode()) + 64
            if size > self.remaining:
                self.lost += 1
                return
            self.remaining -= size
            self.stacks[key] = dict(count=0, frames=frames)
        self.stacks[key]["count"] += 1
        if frame is not None and frame.f_code is not Sampler.invoke.__code__:
            self.truncated += 1

    def _snapshot(self):
        # do not retain any live frames while the sampler sleeps.
        frames = sys._current_frames()
        frames.pop(threading.get_ident(), None)
        if not frames:
            self.lost += 1
        for frame in frames.values():
            try:
                self._observe(frame)
            except Exception:
                self.lost += 1

    def _poll(self):
        while not self.stopped.wait(0.010):
            self.ticks += 1
            try:
                self._snapshot()
            except Exception:
                self.lost += 1

    def invoke(self, run, create_recorder):
        self.worker.start()
        try:
            recorder = create_recorder()
            return recorder.finish(run(recorder))
        finally:
            self.stopped.set()
            self.worker.join()

    def export(self):
        with open(self.report, "x", encoding="utf-8") as stream:
            json.dump(
                dict(
                    runtime=sys.implementation.name,
                    ticks=self.ticks,
                    lost=self.lost,
                    truncated=self.truncated,
                    stacks=list(self.stacks.values()),
                ),
                stream,
                ensure_ascii=False,
                separators=(",", ":"),
            )
