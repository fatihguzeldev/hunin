import math
from time import monotonic_ns


class Hunin:
    def __init__(self):
        self._events = []
        self._counters = {}
        self._dropped = 0
        self._open = 0
        self._start = monotonic_ns()

    def _add(self, kind, name, value, unit):
        if not (isinstance(name, str) and name.strip() and len(name) <= 128
                and isinstance(unit, str) and unit.strip() and len(unit) <= 32
                and type(value) in (int, float) and math.isfinite(value)):
            raise ValueError("invalid Hunin measurement")
        if len(self._events) >= 1024:
            self._dropped += 1
            return None
        row = [kind, name, value, unit]
        self._events.append(row)
        return row

    def measure(self, name, value, unit="1"):
        self._add("measure", name, value, unit)

    def mark(self, name):
        self._add("mark", name, monotonic_ns() - self._start, "ns")

    def counter(self, name, delta=1):
        if type(delta) is not int:
            raise TypeError("integer delta required")
        row = self._counters.get(name)
        if row is not None:
            row[2] += delta
        else:
            first = self._add("counter", name, delta, "count")
            if first is not None:
                self._counters[name] = first

    def span(self, name):
        start = monotonic_ns()
        self._open += 1

        def end():
            nonlocal start
            if start is None:
                raise ValueError("span already ended")
            self._add("span", name, monotonic_ns() - start, "ns")
            self._open -= 1
            start = None
        return end

    def finish(self, output=None):
        return dict(version=1, duration_ns=monotonic_ns() - self._start,
                    dropped=self._dropped + self._open, events=self._events, output=output)
