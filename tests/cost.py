"""Opt-in CPU observation controls on macOS and Linux.

Run python3 tests/cost.py > cost.json after building hunin, or set HUNIN_BIN.
Use --retain DIR to keep isolated projects, then --verify DIR in a fresh session.
--platform includes additional OS accounting and a local UDP transfer in every case.
"""

import argparse
import hashlib
import json
import os
import platform
import resource
import sqlite3
import subprocess
import tempfile
import time
from collections import Counter
from contextlib import closing, nullcontext
from pathlib import Path

from cost_process import observe_pid
from matrix import cli
from workspace import BIN

WORK = Path(__file__).with_name("cost") / "work.c"
STEPS = 250_000_000
INTERVAL_MS = 15
BUFFER = {"max_rows": 96, "max_bytes": 64 * 1024}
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


def file_digest(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(256 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def observe_worker(root, owner, period_ms=40):
    deadline = time.monotonic() + 3
    while True:
        item = cli(root, "get", id=owner)
        pid = (item.get("worker") or {}).get("pid")
        if item["status"] == "active" and pid:
            return observe_pid(pid, period_ms)
        if item["status"] not in ("active", "accepted") or time.monotonic() >= deadline:
            return observe_pid(None, period_ms)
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
        live["process_readings"] = [
            row for row in live.pop("metrics").values() if row["source"] == "process"
        ]
        snapshots.append(live)
        require(live["available_rows"] <= live["max_rows"] == BUFFER["max_rows"], live)
        require(live["bytes"] <= live["max_bytes"] == BUFFER["max_bytes"], live)
        return live

    before = read()
    # In rollback-journal mode an open reader prevents the next writer's commit.
    # Only the isolated test project's database is opened, strictly read-only.
    path = root / "project" / "project.sqlite"
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as reader:
        require(
            reader.execute("PRAGMA journal_mode").fetchone()[0] == "delete",
            "expected DELETE",
        )
        reader.execute("BEGIN")
        reader.execute("SELECT count(*) FROM sqlite_schema").fetchone()
        held = now()
        time.sleep(0.2)
        report["journal_during_hold"] = Path(str(path) + "-journal").exists()
        reader.rollback()
        report["read_lock_ns"] = now() - held
    after = read()
    require(
        report["journal_during_hold"],
        "no evidence a writer reached the stalled destination",
    )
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
    require(
        saved.get("coverage") == "partial" and 0 < saved["rows"] <= BUFFER["max_rows"],
        saved,
    )
    last = read()
    require(last["evictions"] > after["evictions"], "no further wraparound after save")
    t = now()
    stop = cli(root, "control", id=owner, action="stop", request="stop")
    require(wait(root, stop["id"])["status"] == "delivered", "stop not delivered")
    item = wait(root, owner)
    report["stop_ns"] = now() - t
    require(item["status"] == "stopped", item.get("summary"))
    return item, saved["recording"]


def digest(value):
    data = json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
    return hashlib.sha256(data).hexdigest()


def check_monitor(attempt, rows):
    # Only the second read sets the save boundary. The first can be evicted,
    # and the final one observes work after the save.
    snapshots = attempt["monitor"]
    require(len(snapshots) == 3, "missing monitor read")
    for snapshot in snapshots:
        readings = snapshot["process_readings"]
        require(
            sorted((r["name"], r["unit"]) for r in readings)
            == [("cpu_time", "ns"), ("resident_memory", "bytes")],
            "missing or repeated live process reading",
        )
    for reading in snapshots[1]["process_readings"]:
        matches = [
            row
            for row in rows
            if row["_source"] == reading["source"] == "process"
            and all(
                row[key] == reading[key]
                for key in ("name", "unit", "target", "scope", "time_ns", "time_bounds", "value")
            )
        ]
        require(len(matches) == 1, f"saved window disagrees with monitor for {reading['name']}")


def all_rows(root, subject, page=None):
    if page is None:
        page = cli(root, "query", id=subject, limit=1000)
    rows = list(page["rows"])
    while page["cursor"]:
        page = cli(root, "query", id=subject, cursor=page["cursor"], limit=1000)
        rows.extend(page["rows"])
    return rows


def live_probe(root, owner):
    await_file(root / "started")
    time.sleep(0.2)
    begin = now()
    page = cli(root, "query", id=owner, source="process", limit=1000)
    latency = now() - begin
    require(not (root / "work.json").exists(), "work ended before live read")
    result = {"query_ns": latency}
    for name, unit in [("cpu_time", "ns"), ("resident_memory", "bytes")]:
        rows = [r for r in page["rows"] if r["name"] == name and r["unit"] == unit]
        require(len(rows) >= 2, f"missing live {name} series")
        require(all(r["target"] == rows[0]["target"] for r in rows), "unstable target")
        if name == "resident_memory":
            require(
                rows[-1]["value"] > 0 and rows[-1].get("definition"),
                "missing named memory reading",
            )
        if name == "cpu_time":
            require(rows[-1]["value"] > rows[0]["value"], "no CPU progress observed")
        result[name] = {
            "rows": len(rows),
            "unit": unit,
            "first": rows[0]["value"],
            "last": rows[-1]["value"],
            "definition": rows[0].get("definition"),
            "digest": digest(rows),
        }
    return result


def verify(folder):
    root = folder.resolve()
    report = json.loads((root / "cost.json").read_text())
    os.environ["HUNIN_PERMISSIONS"] = "read"
    require(
        not report["binary_changed"]
        and report["hunin_sha256"] == file_digest(BIN),
        "wrong Hunin binary",
    )
    attempts = report["results"]
    ordinary = [name for name in report["modes"] if name not in ("rolling", "live")]
    require(set(MODES) <= set(ordinary) and attempts, "missing cost controls")
    # Earlier reports stored the last round number only on the trials.
    rounds = report.get("rounds", attempts[-1]["round"])
    require(type(rounds) is int and 1 <= rounds <= 10, "invalid round count")
    expected = {(i, mode) for i in range(rounds) for mode in ordinary}
    expected.update((rounds, mode) for mode in ("direct", "live", "rolling"))
    actual = {(r["round"], r["mode"]) for r in attempts}
    require(len(attempts) == len(expected) and actual == expected, "missing or repeated trial")
    checked = 0
    for attempt in attempts:
        require(attempt.get("checked"), attempt.get("error", "incomplete trial"))
        require(
            attempt["folder"] == f'{attempt["round"]:02}-{attempt["mode"]}',
            "trial folder mismatch",
        )
        path = root / attempt["folder"]
        require(path.resolve().parent == root and not path.is_symlink(), "invalid trial location")
        entries = (path / "attempts").read_bytes()
        require(
            entries.decode().splitlines() == [str(attempt["application_pid"])],
            "unexpected workload entries",
        )
        require(
            digest(json.loads((path / "work.json").read_text())) == attempt["work_digest"],
            "workload output changed",
        )
        if attempt["mode"] == "direct":
            continue
        item = wait(path, attempt["recording"])
        require(item["status"] == attempt["status"], "status changed")
        require(
            digest(item["summary"]) == attempt["summary_digest"],
            "checks or limits changed",
        )
        rows = all_rows(path, attempt["subject"])
        require(digest(rows) == attempt["rows_digest"], "saved observations changed")
        if attempt["mode"] == "rolling" and report.get("monitor_readback"):
            check_monitor(attempt, rows)
        if attempt["mode"] == "live":
            for name in ["cpu_time", "resident_memory"]:
                subset = [r for r in rows if r["name"] == name]
                live = attempt["live"][name]
                require(
                    digest(subset[: live["rows"]]) == live["digest"],
                    f"changed live {name} series",
                )
        require((path / "attempts").read_bytes() == entries, "read started the workload")
        checked += 1
    print(
        json.dumps(
            {
                "reopened_recordings": checked,
                "results": len(report["results"]),
                "matched": True,
            }
        )
    )
    return 0


def trial(root, binary, report):
    mode = report["mode"]
    rolling = mode == "rolling"
    count = report["steps"]
    argv = [str(binary), str(count)]
    if report["loopback"]:
        argv.append("loopback")
    if mode == "direct":
        t = now()
        subprocess.run(argv, cwd=root, check=True, timeout=20)
        report["submit_to_result_ns"] = now() - t
    else:
        sources = MODES["combined" if mode in ("live", "rolling") else mode]
        plan = {
            "argv": argv + ["worker"],
            "cwd": str(root),
            "sources": sources,
            "interval_ms": INTERVAL_MS,
        }
        if rolling:
            plan["rolling"] = BUFFER
        else:
            plan["checks"] = {"exit_code": 0}
        cli(root, "init")
        start_size, cpu, t = disk(root), child_cpu(), now()
        owner = report["recording"] = cli(root, "record", request="record", plan=plan)["id"]
        report["submit_ns"] = now() - t
        try:
            if rolling:
                item, subject = rolling_probe(root, owner, report)
            else:
                if mode == "live":
                    report["live"] = live_probe(root, owner)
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
        report["subject"] = subject
        report["summary_digest"] = digest(summary)
        report["checks"] = summary["checks"]
        report["reported_worker_pid"] = (item.get("worker") or {}).get("pid")
        report["status"] = item["status"]
        report["observation_ns"] = summary["execution"]["duration_ns"]
        report["sources"] = [
            {
                key: s.get(key)
                for key in (
                    "id",
                    "status",
                    "coverage",
                    "observations",
                    "rejected",
                    "reason",
                    "missed_intervals",
                    "first_sampling_tick_ns",
                    "last_sampling_tick_ns",
                    "terminal_sampling",
                    "first_delivery_ns",
                    "last_delivery_ns",
                    "gaps",
                )
            }
            for s in summary["sources"]
        ]
        captured = all_rows(root, subject, page)
        report["all_rows_ready_ns"] = now() - t
        report["rows_digest"] = digest(captured)
        report["query_payload_bytes"] = len(json.dumps(captured, separators=(",", ":")).encode())
        rows = report["durable_rows"] = Counter(row["_source"] for row in captured)
        require(set(rows) <= set(sources), rows)
        for source in report["sources"]:
            if source["id"] not in rows:
                require(
                    source["status"] in ("failed", "unavailable") and source["reason"],
                    source,
                )
        if rolling:
            check_monitor(report, captured)
            require(sum(rows.values()) == report["save"]["rows"], rows)
            for s in report["sources"]:
                require(s["coverage"] == "partial" and s["missed_intervals"], s)
                require(
                    any(g["before_ns"] - g["after_ns"] >= 100_000_000 for g in s["gaps"]),
                    "stall gap unreported",
                )
        else:
            require(summary["execution"]["exit_code"] == 0, "workload failed")
            expected_rows = {
                s["id"]: s["observations"] for s in report["sources"] if s["observations"]
            }
            require(dict(rows) == expected_rows, rows)
    # A rolling stop ends observation, not the workload.
    await_file(root / "work.json")
    result = json.loads((root / "work.json").read_text())
    if report["loopback"]:
        require(result.get("loopback_payload_bytes") == 1024, "wrong UDP payload")
    report.update(result)
    report["work_digest"] = digest(result)
    require(
        (root / "attempts").read_text().splitlines() == [str(result["application_pid"])],
        "expected exactly one workload entry",
    )
    if report.get("reported_worker_pid") and result.get("worker_pid"):
        require(
            report["reported_worker_pid"] == result["worker_pid"],
            "worker identity mismatch",
        )
    expected = count * (count - 1) * (2 * count - 1) // 6 % (1 << 64)
    require(result["completed"] == count and result["checksum"] == str(expected), result)
    report["checked"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rounds", type=int, choices=range(1, 11), default=2)
    parser.add_argument("--platform", action="store_true")
    group = parser.add_mutually_exclusive_group()
    group.add_argument(
        "--retain",
        type=Path,
        help="new directory for report, workload and recording projects",
    )
    group.add_argument("--verify", type=Path, help="check retained results without launching work")
    args = parser.parse_args()
    if args.verify:
        return verify(args.verify)
    if args.platform:
        names = ["hardware"]
        if platform.system() == "Darwin":
            names.extend(["macos.host", "macos.disk", "macos.sockets", "macos.nettop", "macos.vm"])
        elif platform.system() == "Linux":
            names.extend(
                [
                    "linux.images",
                    "linux.host",
                    "linux.disk",
                    "linux.io",
                    "linux.sockets",
                    "linux.vm",
                    "linux.cgroup",
                    "linux.perf",
                ]
            )
        MODES.update({name: [name] for name in names})
        MODES["platform_group"] = MODES["combined"] + names
    require(platform.system() in ("Darwin", "Linux"), "macOS or Linux required")
    results = []
    started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    build = file_digest(BIN)
    if args.retain:
        args.retain.mkdir(mode=0o700)
    with nullcontext(args.retain) if args.retain else tempfile.TemporaryDirectory() as temp:
        binary = Path(temp).resolve() / "work"
        subprocess.run(["cc", "-O2", str(WORK), "-o", str(binary)], check=True, timeout=30)
        inventory = cli(binary.parent, "discover")
        for cycle in range(args.rounds + 1):
            long_run = cycle == args.rounds
            modes = ["direct", "live", "rolling"] if long_run else list(MODES)
            if not long_run and cycle % 2:
                modes.reverse()
            batch = []
            for mode in modes:
                steps = STEPS * (10 if long_run else 1)
                report = {
                    "round": cycle,
                    "mode": mode,
                    "steps": steps,
                    "loopback": args.platform,
                    "load_avg": os.getloadavg(),
                }
                results.append(report)
                batch.append(report)
                folder = binary.parent / f"{cycle:02}-{mode}"
                folder.mkdir()
                report["folder"] = folder.name
                try:
                    trial(folder, binary, report)
                except (
                    OSError,
                    RuntimeError,
                    ValueError,
                    KeyError,
                    subprocess.SubprocessError,
                ) as e:
                    report["error"] = f"{type(e).__name__}: {e}"
            base = next(r for r in batch if r["mode"] == "direct")
            for r in batch:
                if r.get("checked") and base.get("checked"):
                    r["application_delta_ns"] = r["application_ns"] - base["application_ns"]
        data = {
            "started_utc": started,
            "host": platform.platform(),
            "machine": platform.machine(),
            "logical_cpus": os.cpu_count(),
            "hunin_sha256": build,
            "binary_changed": build != file_digest(BIN),
            "workload_sha256": file_digest(WORK),
            "executable_sha256": file_digest(binary),
            "compiler": subprocess.check_output(["cc", "--version"], text=True).splitlines()[0],
            "inventory": {
                "host": inventory.get("host"),
                "sources": inventory.get("sources"),
            },
            "modes": MODES | {"rolling": MODES["combined"], "live": MODES["combined"]},
            "environment": {
                "ci": os.getenv("CI") == "true",
                "stdin_tty": os.isatty(0),
                "container_marker": Path("/.dockerenv").exists(),
            },
            "runner_sha256": file_digest(Path(__file__)),
            "rounds": args.rounds,
            "interval_ms": INTERVAL_MS,
            "rolling_limits": BUFFER,
            "monitor_readback": True,
            "results": results,
            "notes": [
                "Uncontrolled host contention. Raw per-round differences from direct execution, no speed inference.",
                "Same cc -O2 sum of squares loop with 8 MiB touched outside the timed loop and held until completion. Wall and process CPU exclude startup and output. Peak RSS is getrusage at output.",
                "Linux application_peak_rss_bytes can include pre-exec launch memory. Use application_image_peak_rss_bytes for the current image's approximate peak (procfs VmHWM) when available.",
                "Empty uses Hunin launch without collectors. Shared worker costs are not assigned to a source.",
                "Worker snapshot at workload output excludes later drain, cleanup, and any detached helpers. macOS uses proc_pid_rusage CPU and lifetime peak physical footprint. Linux uses leader-group procfs user/system ticks and approximate VmHWM peak RSS. Missing fields mean unavailable.",
                "Platform mode keeps a verified 1024-byte UDP datagram queued on loopback in every run. Socket setup and verification fall outside the loop.",
                "macos.nettop starts a separate observer per read. On macOS the worker's completed children CPU includes any reaped helpers through the workload snapshot. CLI CPU through first query excludes the detached worker and harness.",
                "Disk growth is project file length delta after initialization. Temporary write volume and peak disk use are unknown.",
                "First query includes CLI startup and decoding. Result time runs from submission through first page or direct process exit.",
                "The live longer run reads process CPU and resident memory while work is still active.",
                "The rolling longer run uses the same work with slow reads, a blocked commit, a partial save and early stop. Stop includes control delivery and waiting for closure.",
                "Monitor bounds checked at snapshots only. Evictions are cumulative then, gaps and rejected rows are source reports. Unknown coverage cannot prove no loss.",
            ],
        }
        if args.retain:
            (args.retain / "cost.json").write_text(json.dumps(data, indent=2))
        print(json.dumps(data, indent=2))
        return int(data["binary_changed"] or any("error" in r for r in results))


if __name__ == "__main__":
    raise SystemExit(main())
