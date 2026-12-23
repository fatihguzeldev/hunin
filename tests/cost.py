"""Opt-in CPU observation controls on macOS and Linux.

Run python3 tests/cost.py > cost.json after building hunin, or set HUNIN_BIN.
All captures, the compiled workload and the induced writer stall are disposable.
"""

import argparse
from collections import Counter
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import platform
import resource
import sqlite3
import subprocess
import tempfile
import time

from matrix import cli
from workspace import BIN

WORK = Path(__file__).with_name("cost") / "work.c"
STEPS = 250_000_000
INTERVAL_MS = 15
BUFFER = dict(max_rows=96, max_bytes=64 * 1024)
MODES = {
    "direct": None,
    "empty": [],
    "process": ["process"],
    "threads": ["threads"],
    "combined": ["process", "threads"],
}
now = time.perf_counter_ns


def require(condition, message):
    if not condition:
        raise RuntimeError(str(message))


def await_file(path):
    deadline = time.monotonic() + 20
    while not path.exists():
        require(time.monotonic() < deadline, f"timeout waiting for {path.name}")
        time.sleep(0.01)


def child_cpu():
    u = resource.getrusage(resource.RUSAGE_CHILDREN)
    return round((u.ru_utime + u.ru_stime) * 1e9)


def disk(root):
    size = 0
    for path in (root / "project").rglob("*"):
        try:
            if path.is_file():
                size += path.stat().st_size
        except FileNotFoundError:
            pass  # The worker may unlink its empty lock after closing the recording.
    return size


def wait(root, handle):
    item = cli(root, "wait", id=handle, timeout_ms=20000)
    require(not item.get("timed_out"), "recording or control did not settle")
    return item


def rolling_probe(root, owner, report):
    await_file(root / "started")
    snapshots = report["monitor"] = []

    def read():
        time.sleep(0.35)
        t = now()
        live = cli(root, "monitor", id=owner)
        live["read_ns"] = now() - t
        del live["metrics"]
        snapshots.append(live)
        require(live["available_rows"] <= live["max_rows"] == BUFFER["max_rows"], live)
        require(live["bytes"] <= live["max_bytes"] == BUFFER["max_bytes"], live)
        return live

    before = read()
    # In rollback-journal mode an open reader prevents the next writer's commit.
    # Only the isolated test project's database is opened, strictly read-only.
    path = root / "project" / "project.sqlite"
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as reader:
        require(reader.execute("PRAGMA journal_mode").fetchone()[0] == "delete", "expected DELETE")
        reader.execute("BEGIN")
        reader.execute("SELECT count(*) FROM sqlite_schema").fetchone()
        held = now()
        time.sleep(0.2)
        report["journal_during_hold"] = Path(str(path) + "-journal").exists()
        reader.rollback()
        report["read_lock_ns"] = now() - held
    after = read()
    require(report["journal_during_hold"], "no evidence a writer reached the stalled destination")
    require(after["evictions"] > before["evictions"], "rolling wraparound not observed")
    t = now()
    save = cli(
        root,
        "control",
        id=owner,
        action="save",
        request="save",
        start_ns=0,
        end_ns=after["last_ns"] + 1,
    )
    saved = report["save"] = wait(root, save["id"])["outcome"]
    report["save_ns"] = now() - t
    require(saved.get("coverage") == "partial" and 0 < saved["rows"] <= BUFFER["max_rows"], saved)
    last = read()
    require(last["evictions"] > after["evictions"], "no further wraparound after save")
    t = now()
    stop = cli(root, "control", id=owner, action="stop", request="stop")
    require(wait(root, stop["id"])["status"] == "delivered", "stop not delivered")
    item = wait(root, owner)
    report["stop_ns"] = now() - t
    require(item["status"] == "stopped", item.get("summary"))
    return item, saved["recording"]


def trial(root, binary, report):
    mode = report["mode"]
    rolling = mode == "rolling"
    count = report["steps"]
    argv = [str(binary), str(count)]
    if mode == "direct":
        t = now()
        subprocess.run(argv, cwd=root, check=True, timeout=20)
        report["submit_to_result_ns"] = now() - t
    else:
        sources = MODES["combined" if rolling else mode]
        plan = dict(argv=argv + ["worker"], cwd=str(root), sources=sources, interval_ms=INTERVAL_MS)
        if rolling:
            plan["rolling"] = BUFFER
        else:
            plan["checks"] = dict(exit_code=0)
        cli(root, "init")
        start_size, cpu, t = disk(root), child_cpu(), now()
        owner = cli(root, "record", request="record", plan=plan)["id"]
        report["submit_ns"] = now() - t
        try:
            if rolling:
                item, subject = rolling_probe(root, owner, report)
            else:
                item, subject = wait(root, owner), owner
        except Exception:
            # A failed assertion must not remove the project under a live writer.
            wait(root, owner)
            raise
        report["submit_to_closed_ns"] = now() - t
        query_start = now()
        page = cli(root, "query", id=subject, limit=1000)
        report["query_ns"] = now() - query_start
        report["submit_to_result_ns"] = now() - t
        report["cli_cpu_ns"] = child_cpu() - cpu
        report["disk_growth_bytes"] = disk(root) - start_size
        summary = item["summary"]
        report["status"] = item["status"]
        report["observation_ns"] = summary["execution"]["duration_ns"]
        report["sources"] = [
            {
                key: s[key]
                for key in (
                    "id",
                    "status",
                    "coverage",
                    "observations",
                    "rejected",
                    "reason",
                    "missed_intervals",
                    "first_delivery_ns",
                    "last_delivery_ns",
                    "gaps",
                )
            }
            for s in summary["sources"]
        ]
        while page["cursor"]:
            tail = cli(root, "query", id=subject, cursor=page["cursor"], limit=1000)
            page["rows"].extend(tail["rows"])
            page["cursor"] = tail["cursor"]
        rows = report["durable_rows"] = Counter(row["_source"] for row in page["rows"])
        require(set(rows) == set(sources), rows)
        if rolling:
            require(sum(rows.values()) == report["save"]["rows"], rows)
            for s in report["sources"]:
                require(s["coverage"] == "partial" and s["missed_intervals"], s)
                require(
                    any(g["before_ns"] - g["after_ns"] >= 100_000_000 for g in s["gaps"]),
                    "stall gap unreported",
                )
        else:
            require(summary["execution"]["exit_code"] == 0, "workload failed")
            require(rows == {s["id"]: s["observations"] for s in report["sources"]}, rows)
    # A rolling stop ends observation, not the workload.
    await_file(root / "work.json")
    result = json.loads((root / "work.json").read_text())
    report.update(result)
    expected = count * (count - 1) * (2 * count - 1) // 6 % (1 << 64)
    require(result["completed"] == count and result["checksum"] == str(expected), result)
    report["checked"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rounds", type=int, choices=range(1, 11), default=2)
    args = parser.parse_args()
    require(platform.system() in ("Darwin", "Linux"), "macOS or Linux required")
    results = []
    started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    build = hashlib.sha256(BIN.read_bytes()).hexdigest()
    with tempfile.TemporaryDirectory() as temp:
        binary = Path(temp).resolve() / "work"
        subprocess.run(["cc", "-O2", str(WORK), "-o", str(binary)], check=True, timeout=30)
        for cycle in range(args.rounds + 1):
            long_run = cycle == args.rounds
            modes = ["direct", "rolling"] if long_run else list(MODES)
            if not long_run and cycle % 2:
                modes.reverse()
            batch = []
            for mode in modes:
                steps = STEPS * (10 if long_run else 1)
                report = dict(round=cycle, mode=mode, steps=steps, load_avg=os.getloadavg())
                results.append(report)
                batch.append(report)
                with tempfile.TemporaryDirectory(dir=temp) as folder:
                    try:
                        trial(Path(folder).resolve(), binary, report)
                    except Exception as e:
                        report["error"] = str(e)
            base = next(r for r in batch if r["mode"] == "direct")
            for r in batch:
                if r.get("checked") and base.get("checked"):
                    r["application_delta_ns"] = r["application_ns"] - base["application_ns"]
        data = dict(
            started_utc=started,
            host=platform.platform(),
            machine=platform.machine(),
            logical_cpus=os.cpu_count(),
            hunin_sha256=build,
            binary_changed=build != hashlib.sha256(BIN.read_bytes()).hexdigest(),
            workload_sha256=hashlib.sha256(WORK.read_bytes()).hexdigest(),
            executable_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
            compiler=subprocess.check_output(["cc", "--version"], text=True).splitlines()[0],
            modes=MODES | {"rolling": MODES["combined"]},
            interval_ms=INTERVAL_MS,
            rolling_limits=BUFFER,
            results=results,
            notes=[
                "Uncontrolled host contention. Raw per-round differences from direct execution, no speed inference.",
                "Same cc -O2 sum of squares loop. Wall and process CPU exclude startup and output. Peak RSS is getrusage at output.",
                "Empty uses Hunin launch without collectors. Shared worker costs are not assigned to a source.",
                "Worker CPU and lifetime peak physical footprint use proc_pid_rusage on macOS at workload output. Later drain and cleanup are excluded. Missing fields mean unavailable.",
                "No separate collector helpers requested. CLI CPU is reaped children through first query, excluding detached worker and harness.",
                "Disk growth is project file length delta after initialization. Temporary write volume and peak disk use are unknown.",
                "First query includes CLI startup and decoding. Result time runs from submission through first page or direct process exit.",
                "Rolling is a separate longer pair with slow reads, a blocked commit, a partial save and early stop. Stop includes control delivery and waiting for closure.",
                "Monitor bounds checked at snapshots only. Evictions are cumulative then, gaps and rejected rows are source reports. Unknown coverage cannot prove no loss.",
            ],
        )
        print(json.dumps(data, indent=2))
        return int(data["binary_changed"] or any("error" in r for r in results))


if __name__ == "__main__":
    raise SystemExit(main())
