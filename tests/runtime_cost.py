"""Compare matched work with runtime instrumentation disabled and enabled."""

import argparse
from collections import Counter
from itertools import combinations
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys

from cost import (
    BIN,
    all_rows,
    child_cpu,
    cli,
    digest,
    disk,
    file_digest,
    now,
    observe_pid,
    observe_worker,
    require,
    wait,
)
from cost_workload import build, expected
from matrix import tool_path

PROFILES = {
    "python": ["python.wall", "python.calls", "python.cprofile", "python.memory"],
    "pypy": ["python.wall", "python.calls", "python.cprofile", "pypy.jit"],
    "go": ["go.cpu"],
    "ruby": ["ruby.wall", "ruby.calls"],
    "php": ["php.calls"],
    "java": ["hotspot.jfr"],
    "csharp": ["coreclr.eventpipe"],
    "node": ["node.cpu", "node.tasks", "node.memory"],
    "deno": ["deno.cpu", "deno.tasks"],
    "bun": ["bun.cpu"],
}
for name in ("c", "cpp", "rust"):
    PROFILES[name] = (
        ["macos.sample", "macos.unwind"]
        if sys.platform == "darwin"
        else ["linux.wall" if name == "rust" else "linux.calls", "linux.unwind"]
    )


def modes(runtime):
    yield None
    yield []
    yield ["process"]
    yield ["sdk"]
    yield ["process", "sdk"]
    profiles = PROFILES[runtime]
    for size in range(1, len(profiles) + 1 if runtime in ("node", "deno") else 2):
        for group in combinations(profiles, size):
            yield list(group)
            yield ["process", "sdk", *group]


def configure(plan, sources):
    settings = dict(plan, sources=sources, checks=dict(plan["checks"]))
    if "sdk" not in sources:
        del settings["checks"]["sdk"]
    if any(s in sources for s in ["python.calls", "ruby.calls", "php.calls"]):
        settings["function"] = "measured"
    if "php.calls" in sources and os.getenv("HUNIN_XDEBUG"):
        settings["xdebug"] = os.environ["HUNIN_XDEBUG"]
    if "hotspot.jfr" in sources and shutil.which("jfr"):
        settings["jfr_tool"] = str(Path(tool_path("jfr")).resolve())
    if "coreclr.eventpipe" in sources and os.getenv("HUNIN_TRACE_EXPORT"):
        settings["eventpipe_tool"] = os.environ["HUNIN_TRACE_EXPORT"]
    return settings


def lines(root):
    log = root / "work.log"
    return log.read_text().splitlines() if log.exists() else []


def verify_work(witness, pid, count, runtime):
    require(len(witness) == 2 and witness[0] == str(pid), ("expected exactly one entry", witness))
    steps, answer, ns = map(int, witness[1].split())
    require(steps == count and answer == expected(steps, runtime) and ns > 0, witness)
    return ns


def trial(root, base, count, runtime, attempt):
    sources = attempt["requested"]
    before = lines(root)
    if sources is None:
        begin = now()
        env = {k: v for k, v in os.environ.items() if not k.startswith("HUNIN_")}
        with subprocess.Popen(
            base["argv"],
            cwd=root,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        ) as proc:
            with observe_pid(proc.pid, 15) as observer:
                try:
                    stdout, stderr = proc.communicate(timeout=40)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.communicate()
                    raise
        attempt.update(submit_to_result_ns=now() - begin, observer=observer)
        require(
            proc.returncode == 0 and stdout == b"1777\n", (proc.returncode, stdout, stderr[:500])
        )
        pid = proc.pid
        attempt["closed"] = True
    else:
        plan = configure(base, sources)
        preview = cli(root, "preview", plan=plan)
        attempt["preview"] = preview
        require(preview["admissible"], [(s["id"], s.get("reason")) for s in preview["sources"]])
        start_size, cpu, begin = disk(root), child_cpu(), now()
        owner = attempt["recording"] = cli(
            root, "record", request=f"cost-{attempt['position']}", plan=plan, preview=preview
        )["id"]
        attempt["submit_ns"] = now() - begin
        with observe_worker(root, owner, 15) as observer:
            result = wait(root, owner)
        closed = now()
        summary = result["summary"]
        execution = summary["execution"]
        require(execution["exited"] is True, "unconfirmed workload exit")
        attempt["closed"] = True
        pid = execution["pid"]
        page = cli(root, "query", id=owner, limit=1000)
        first = now()
        rows = all_rows(root, owner, page)
        ready = now()
        attempt.update(
            submit_to_closed_ns=closed - begin,
            observer=observer,
            query_ns=first - closed,
            submit_to_result_ns=first - begin,
            all_rows_ready_ns=ready - begin,
            cli_cpu_ns=child_cpu() - cpu,
            disk_growth_bytes=disk(root) - start_size,
            rows_digest=digest(rows),
            summary_digest=digest(summary),
            sources=summary["sources"],
            status=result["status"],
            checks=summary["checks"],
            originals=result["originals"],
            row_count=len(rows),
            worker_pid=result["worker"]["pid"],
        )
        require(
            result["status"] in ("complete", "partial") and execution["exit_code"] == 0,
            (
                result["status"],
                [(s["id"], s.get("reason")) for s in summary["sources"]],
                execution["stderr"][:300],
            ),
        )
        require(all(c["passed"] for c in summary["checks"]), summary["checks"])
        require(set(sources) == {s["id"] for s in summary["sources"]}, sources)
        # An accepted file is one delivery even when it decodes into thousands
        # of observations. Preserve both counts, including zero decoded rows.
        decoded = attempt["rows_by_source"] = Counter(r["_source"] for r in rows)
        require(set(decoded) <= set(sources), "unexpected source")
        files = {f["source"] for f in result["originals"] if f["format"] != "jsonl"}
        for source in summary["sources"]:
            name = source["id"]
            if name not in files:
                require(decoded[name] == source["observations"], (name, "row count mismatch"))
        require(observer["pid"] == attempt["worker_pid"], "worker identity unavailable")
    log = lines(root)
    require(log[: len(before)] == before, "prior application log changed")
    witness = log[len(before) :]
    attempt.update(
        application_pid=pid,
        witness=witness,
        application_ns=verify_work(witness, pid, count, runtime),
    )
    sampled = {p["pid"] for p in observer["processes"]}
    require(
        {observer["pid"], pid} <= sampled
        and not any(k in observer for k in ("error", "reused_pid")),
        observer,
    )


def verify(root, report):
    os.environ["HUNIN_PERMISSIONS"] = "read"
    require(file_digest(BIN) == report["binary"], "changed Hunin binary")
    requested = report["requested"]
    require(
        requested
        and len(requested) == len(set(requested))
        and set(requested) <= set(PROFILES)
        and [group["runtime"] for group in report["runs"]] == requested
        and 1 <= report["rounds"] <= 10,
        "missing or changed runtime schedule",
    )
    total = partial = 0
    for group in report["runs"]:
        folder = root / group["runtime"]
        log = lines(folder)
        require(digest(log) == group["log_digest"], "workload log changed")
        require(not group.get("error"), group.get("error"))
        for path, sha in group["build"]["inputs"].items():
            require(file_digest(folder / path) == sha, path)
        witnesses = []
        seen = set()
        schedule = [
            (r, sources)
            for r in range(report["rounds"])
            for sources in list(modes(group["runtime"]))[:: 1 if r % 2 == 0 else -1]
        ]
        require(len(group["attempts"]) == len(schedule), "wrong attempt count")
        for position, attempt in enumerate(group["attempts"]):
            require(
                position == attempt["position"]
                and schedule[position] == (attempt["round"], attempt["requested"]),
                "wrong attempt order",
            )
            require(
                ("recording" in attempt) == (attempt["requested"] is not None),
                "missing or extra recording",
            )
            require(attempt["ok"], attempt.get("error"))
            witnesses += attempt["witness"]
            require(
                verify_work(
                    attempt["witness"], attempt["application_pid"], group["steps"], group["runtime"]
                )
                == attempt["application_ns"],
                "changed work",
            )
            if "recording" in attempt:
                key = attempt["recording"]
                require(key not in seen, "repeated recording")
                seen.add(key)
                item = cli(folder, "get", id=key)
                require(
                    item["status"] == attempt["status"]
                    and item["status"] in ("complete", "partial")
                    and item["summary"]["execution"]["pid"] == attempt["application_pid"],
                    key,
                )
                require(
                    {s["id"] for s in item["summary"]["sources"]} == set(attempt["requested"]), key
                )
                require(digest(item["summary"]) == attempt["summary_digest"], key)
                require(digest(all_rows(folder, key)) == attempt["rows_digest"], key)
                require(item["originals"] == attempt["originals"], key)
                total += 1
                partial += int(item["status"] == "partial")
        require(witnesses == log == lines(folder), "unexpected application entry")
    print(json.dumps(dict(reopened_recordings=total, partial=partial, matched=True)))
    return partial


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--retain", type=Path)
    mode.add_argument("--verify", type=Path)
    parser.add_argument("--run", nargs="+", choices=PROFILES, default=list(PROFILES))
    parser.add_argument("--rounds", type=int, default=2)
    parser.add_argument("--interval-ms", type=int, default=15)
    parser.add_argument(
        "--allow-partial",
        action="store_true",
        help="accept a partial observation for a cost-only run. retains failure details",
    )
    args = parser.parse_args()
    if args.verify:
        partial = verify(args.verify, json.loads((args.verify / "cost.json").read_text()))
        raise SystemExit(int(partial > 0 and not args.allow_partial))
    if not 1 <= args.rounds <= 10 or len(set(args.run)) != len(args.run) or args.interval_ms < 1:
        parser.error("choose 1..10 rounds, positive cadence and distinct runtimes")
    root = args.retain.resolve()
    root.mkdir(parents=True)
    report = dict(
        binary=file_digest(BIN),
        host=platform.platform(),
        arch=platform.machine(),
        uid=os.getuid(),
        rounds=args.rounds,
        requested=args.run,
        runs=[],
    )
    failed = False
    for rt in args.run:
        folder = root / rt
        folder.mkdir()
        run = dict(runtime=rt, attempts=[])
        report["runs"].append(run)
        try:
            cli(folder, "init")
            builder = build
            if rt in ("node", "deno", "bun"):
                from js_cost_workload import build as builder
            plan, metadata, count = builder(folder, rt)
            plan["interval_ms"] = args.interval_ms
            run.update(plan=plan, build=metadata, steps=count)
            for r in range(args.rounds):
                trials = list(modes(rt))[:: 1 if r % 2 == 0 else -1]
                batch = []
                for sources in trials:
                    entry = dict(requested=sources, round=r, position=len(run["attempts"]))
                    run["attempts"].append(entry)
                    batch.append(entry)
                    try:
                        trial(folder, plan, count, rt, entry)
                        entry["ok"] = True
                        if entry.get("status") == "partial":
                            print(
                                rt,
                                sources,
                                [
                                    (s["id"], s.get("reason"))
                                    for s in entry["sources"]
                                    if s["status"] != "complete"
                                ],
                                flush=True,
                            )
                            failed |= not args.allow_partial
                    except Exception as err:
                        entry.update(ok=False, error=str(err)[:1000])
                        print(rt, sources, entry["error"][:350], flush=True)
                        failed = True
                        if not entry.get("closed"):
                            raise
                direct = next(t for t in batch if t["requested"] is None)
                for t in batch:
                    if t["ok"] and direct["ok"]:
                        t["application_delta_ns"] = t["application_ns"] - direct["application_ns"]
        except Exception as err:
            run["error"] = str(err)[:1000]
            failed = True
            print(rt, run["error"], flush=True)
        run["log_digest"] = digest(lines(folder))
        run["partial_recordings"] = sum(t.get("status") == "partial" for t in run["attempts"])
        (root / "cost.json").write_text(json.dumps(report, indent=2))
        print(
            rt,
            sum(t["ok"] for t in run["attempts"]),
            "/",
            len(run["attempts"]),
            "checked,",
            run["partial_recordings"],
            "partial",
            flush=True,
        )
        if "error" in run:
            break
    raise SystemExit(int(failed))


if __name__ == "__main__":
    main()
