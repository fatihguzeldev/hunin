"""Recompute a browser operation's independent timing against both periodic series."""

import hashlib
import itertools
import json
import os

from repeated import require

MODES = ("launch", "prepared", "combined", "attach")
PERIOD_NS = 100_000_000


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def events_from(witness):
    pairs = [entry for i in range(10) for entry in (f"begin/{i}", f"end/{i}/1777")]
    if witness["mode"] in ("launch", "attach"):
        events = witness["requests"]
        names = ["early/10", "start", *pairs, "done", "after/1777"]
        require([key for key, _ in events] == names, "unexpected independent browser sequence")
        stamps = [stamp for _, stamp in events]
        require(all(a < b for a, b in itertools.pairwise(stamps)), "invalid request chronology")
        return [stamp for _, stamp in events[2:-2]]
    # The prepared page uses only same-origin requests. Keep just the two
    # marker types from the browser's independent network log.
    markers = witness["markers_utc_ns"]
    require(len(markers) == 20 and markers == sorted(markers), "invalid marker chronology")
    lo, hi = witness["offset_ns"]
    require(0 <= hi - lo < 5_000_000, "wall clock changed during observation")
    margin = 2_000_000 if witness["runtime"] == "chromium" else 1_000
    require(witness["rounding_ns"] == margin, "unexpected timestamp resolution")
    return [n + (lo - margin if i % 2 == 0 else hi + margin) for i, n in enumerate(markers)]


def prove(read, witness):
    mode = witness["mode"]
    times = events_from(witness)
    item = read("get", id=witness["recording"])
    # A later recording advances the workspace revision. Hash the stable
    # snapshot at this recording's own version, still requiring it to exist now.
    if item["revision"] != item["version"]:
        item = read("get", id=witness["recording"], revision=item["version"])
    summary = item["summary"]
    execution = summary["execution"]
    require(item["status"] == ("stopped" if mode == "attach" else "complete"), "wrong outcome")
    require(item["plan"]["mode"] == ("prepared" if mode == "combined" else mode), "wrong mode")
    anchor = execution["clock_anchor"]
    require(
        anchor["clock"] in ("mach_absolute_time", "CLOCK_MONOTONIC", "QueryPerformanceCounter"),
        "unknown host clock",
    )
    pid = item["plan"]["pid"] if mode == "attach" else execution["pid"]
    scope = {"id": item["id"], "revision": item["version"]}
    readings = read("query", source="process", **scope, limit=1000)
    rows = readings["rows"]
    require(
        not readings.get("cursor") and {r["pid"] for r in rows} == {pid}, "wrong process series"
    )
    require(len({r["target"] for r in rows}) == 1, "mixed process lifetimes")
    series = {}
    for name in ("cpu_time", "resident_memory"):
        metric = [r for r in rows if r["name"] == name]
        require(len(metric) > 1, "missing process readings")
        for r in metric:
            require(
                r["sampling_period_ns"] == PERIOD_NS
                and r["time_bounds"] == [r["read_start_ns"], r["time_ns"]]
                and r["read_start_ns"] <= r["time_ns"]
                and r["value"] is not None,
                "invalid acquisition or measurement",
            )
        series[name] = [{k: r[k] for k in ("_row", "value", "unit", "time_bounds")} for r in metric]
    cpu = [r["time_bounds"] for r in series["cpu_time"]]
    require(cpu == [r["time_bounds"] for r in series["resident_memory"]], "different acquisitions")
    require(all(a[1] <= b[0] for a, b in itertools.pairwise(cpu)), "overlapping acquisitions")
    proof = []
    for i, (start, end) in enumerate(zip(times[::2], times[1::2], strict=True)):
        require(start < end, "invalid independent operation envelope")
        lower = start - anchor["host_ns"] + anchor["session_lower_ns"]
        upper = end - anchor["host_ns"] + anchor["session_upper_ns"]
        for j, (left, right) in enumerate(itertools.pairwise(cpu)):
            if left[1] < lower <= upper < right[0]:
                proof.append(
                    {
                        "operation": i,
                        "peer_ns": [start, end],
                        "envelope_ns": [lower, upper],
                        "between_ns": [left[1], right[0]],
                        "acquisitions": [j, j + 1],
                    }
                )
                break
    require(proof, "no independently timed operation between process samples")
    # Query every distinct open gap, including both metrics. The empty view
    # must not be the result of a reading straddling a query boundary.
    for left, right in sorted({tuple(p["between_ns"]) for p in proof}):
        gap = read("query", source="process", query={"interval": [left + 1, right]}, **scope)
        result = gap["result"]
        require(
            not gap["rows"] and not result["included"] and not result.get("indeterminate"),
            "periodic reading in claimed gap",
        )
    sdk = []
    if mode == "combined":
        events = read("query", source="sdk", query={"where": {"name": "short"}}, **scope)["rows"]
        require(
            [(r["operation"], r["value"]) for r in events] == [(str(i), 1777) for i in range(10)],
            "missing independent operation result in SDK",
        )
        sdk = [
            {k: r[k] for k in ("_row", "operation", "value", "unit", "context", "source_ms")}
            for r in events
        ]
    return {
        "recording": item["id"],
        "revision": item["version"],
        "pid": pid,
        "target": rows[0]["target"],
        "receipt": digest(item),
        "witness": digest(witness),
        "anchor": anchor,
        "period_ns": PERIOD_NS,
        "short": proof,
        "acquisitions": series,
        "sdk_events": sdk,
        "scope": "Browser root process only. No periodic reading during the bracketed operation. "
        "CPU cost of the operation remains unknown. Endpoint changes can include unrelated work.",
    }


def verify(directory, client, binary, browsers):
    os.environ["HUNIN_PERMISSIONS"] = "read"
    root = directory.resolve(strict=True)
    client.project = root / "project"
    require(not client.project.is_symlink(), "moved retained project")
    before = client.run_op("status")["revision"]
    report = json.loads((root / "short.json").read_text())
    require(report["binary"] == hashlib.sha256(binary.read_bytes()).hexdigest(), "wrong build")
    runtimes = report["runtimes"]
    require(runtimes and set(runtimes) <= set(browsers), "unknown browser")
    expected = [(runtime, variant) for runtime in runtimes for variant in ("js", "ts")]
    seen = set()
    total = 0
    for case, (runtime, variant) in zip(report["cases"], expected, strict=True):
        require(
            case["passed"] and (case["runtime"], case["variant"]) == (runtime, variant),
            "wrong case",
        )
        for run, mode in zip(case["runs"], MODES, strict=True):
            require(run["short_work"] and run["mode"] == mode, "missing short-work control")
            path = root / f"{runtime}-{variant}-{mode}.witness"
            require(not path.is_symlink() and path.stat().st_size <= 4096, "invalid witness")
            witness = json.loads(path.read_text())
            handle = run["recording"]
            require(handle not in seen and witness["recording"] == handle, "wrong recording")
            require(
                (witness["runtime"], witness["variant"], witness["mode"])
                == (runtime, variant, mode),
                "wrong witness",
            )
            observed = prove(client.run_op, witness)
            require(all(run[k] == v for k, v in observed.items()), "changed operation proof")
            seen.add(handle)
            total += len(observed["short"])
    require(client.run_op("status")["revision"] == before, "verification changed project")
    print(
        json.dumps(
            {"matched": True, "recordings": len(seen), "operations": total, "revision": before}
        )
    )
