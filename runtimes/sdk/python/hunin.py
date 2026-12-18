import json
import os
import math
from time import perf_counter_ns


class Hunin:
    def __init__(self):
        self._events = []
        self._counters = {}
        self._dropped = 0
        self._open = 0
        self._rows = []
        self._many = set()
        self._status = {}
        self._remaining = 960 * 1024
        self._invalid = self._finished = False
        for line in os.getenv("HUNIN_RECORDS", "").split("\n"):
            if line:
                self._status[line[1:]] = dict(retained=0, dropped=0, complete=False)
                if line[0] == "+":
                    self._many.add(line[1:])
        self._start = perf_counter_ns()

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
        self._add("mark", name, perf_counter_ns() - self._start, "ns")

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
        start = perf_counter_ns()
        self._open += 1

        def end():
            nonlocal start
            if start is None:
                raise ValueError("span already ended")
            self._add("span", name, perf_counter_ns() - start, "ns")
            self._open -= 1
            start = None
        return end

    @staticmethod
    def _snapshot(payload):
        remaining = 65536

        def copy(value, depth):
            nonlocal remaining
            kind = type(value)
            if kind in (list, dict):
                if depth > 8:
                    raise ValueError
                remaining -= 2 + max(len(value) - 1, 0)
                if remaining < 0:
                    raise ValueError
                if kind is list:
                    return [copy(x, depth + 1) for x in value]
                result = {}
                for key, item in value.items():
                    if type(key) is not str:
                        raise ValueError
                    remaining -= 1
                    result[copy(key, depth)] = copy(item, depth + 1)
                return result
            if (kind not in (int, float, bool, str, type(None)) or
                    (kind is int and not -(1 << 63) <= value < (1 << 64)) or
                    (kind is str and len(value) > remaining)):
                raise ValueError
            remaining -= len(json.dumps(value, ensure_ascii=False, allow_nan=False).encode())
            if remaining < 0:
                raise ValueError
            return value

        if type(payload) is not dict:
            raise ValueError
        return copy(payload, 1), 65536 - remaining

    def record(self, name, payload):
        if self._finished or self._invalid:
            return False
        s = self._status.get(name) if type(name) is str else None
        if not s or s["complete"] or (name not in self._many and s["dropped"]):
            self._invalid = True
            return False
        try:
            data, size = self._snapshot(payload)
        except (TypeError, ValueError, OverflowError):
            self._invalid = True
            return False
        size += len(json.dumps(name, ensure_ascii=False).encode()) + 4
        if len(self._rows) >= 256 or size > self._remaining:
            s["dropped"] += 1
            return False
        self._remaining -= size
        self._rows.append([name, data])
        s["retained"] += 1
        s["complete"] = name not in self._many
        return True

    def complete(self, name):
        if self._finished or self._invalid:
            return False
        if type(name) is not str or name not in self._many or self._status[name]["complete"]:
            self._invalid = True
            return False
        self._status[name]["complete"] = True
        return True

    def finish(self, output=None):
        report = dict(version=1, duration_ns=perf_counter_ns() - self._start,
                    dropped=self._dropped + self._open, events=self._events, output=output)
        self._finished = True
        if self._invalid:
            report["custom"] = None
        elif self._status:
            report["custom"] = dict(status=self._status, rows=self._rows)
        return report
