"""Matched single-pass controls for the bundled Metal or CUDA probe."""

import argparse
import json
import os
import platform
import subprocess
from pathlib import Path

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

WITNESS = Path(__file__).with_name("cost") / "gpu.c"
SOURCE = {"metal": "metal.compute", "cuda": "cuda.events"}


def build(root, device):
    sdk = cli(root, "sdk", language=device)
    for name, text in sdk["files"].items():
        if name == "main.swift":
            text = """@_silgen_name("gpu_begin") func gpuBegin()
@_silgen_name("gpu_end") func gpuEnd(_ first: UInt32, _ count: UInt32, _ sum: UInt64)
""" + text.replace("let width = mode", "gpuBegin()\n        let width = mode").replace(
                "    }\n    print(checksum)",
                "        gpuEnd(checksum, UInt32(inputs.count * count), imageSum)\n    }\n    print(checksum)",
            )
        if name == "probe.cu":
            text = (
                text.replace(
                    "static void run(",
                    'extern "C" void gpu_begin();\nextern "C" void gpu_end(uint32_t,uint32_t,uint64_t);\nstatic void run(',
                )
                .replace("auto metrics = session", "gpu_begin();\n        auto metrics = session")
                .replace(
                    "if (p + 1 == passes) std::cout",
                    "gpu_end(output[0], 2 * count, 0);\n        if (p + 1 == passes) std::cout",
                )
            )
        (root / name).write_text(text)
    (root / "witness.c").write_bytes(WITNESS.read_bytes())
    subprocess.run(
        ["cc", "-O2", "-c", "witness.c", "-o", "witness.o"], cwd=root, check=True, timeout=30
    )
    command = list(sdk["build"])
    command.insert(command.index("-o"), "witness.o")
    subprocess.run(command, cwd=root, timeout=120, check=True)
    return sdk["version"], [*sdk["plan"]["inputs"], "witness.c", "witness.o"]


def check_work(folder, device):
    work = json.loads((folder / "work.json").read_text())
    require(
        (folder / "attempts").read_text().splitlines() == [str(work["application_pid"])],
        "unexpected workload entries",
    )
    expected = (3 * 65536, 4096 * 0xFF00FFFF) if device == "metal" else (2 * 16384, 0)
    require((work["checked_words"], work["rgba8_word_sum"]) == expected, work)
    require(work["first"] == 1777 and work["application_ns"] > 0, work)
    return work


def trial(root, inputs, device, counters, sources, attempt):
    folder = root / attempt["folder"]
    folder.mkdir()
    argv = [str(root / "probe"), "mixed" if device == "metal" else "baseline"]
    if sources is None:
        # Transport variables must not turn a direct control into a recording.
        env = {k: v for k, v in os.environ.items() if not k.upper().startswith("HUNIN_")}
        begin = now()
        with (
            subprocess.Popen(argv, cwd=folder, env=env, stdout=subprocess.PIPE) as proc,
            observe_pid(proc.pid, 10) as observer,
        ):
            try:
                output, _ = proc.communicate(timeout=45)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.communicate()
                raise
        attempt.update(submit_to_result_ns=now() - begin, observer=observer)
        require(proc.returncode == 0 and output == b"1777\n", "direct output check")
    else:
        cli(folder, "init")
        plan = {
            "mode": "prepared",
            "argv": argv,
            "sources": sources,
            "cwd": str(folder),
            "inputs": [str(root / name) for name in inputs],
            "interval_ms": 10,
            "checks": {"stdout": "1777\n", "exit_code": 0},
            "preparation_ms": 30000,
        }
        if counters and SOURCE[device] in sources:
            plan["gpu"] = {"passes": [counters]}
        start_size, cpu, begin = disk(folder), child_cpu(), now()
        owner = attempt["recording"] = cli(folder, "record", request="trial", plan=plan)["id"]
        attempt["submit_ns"] = now() - begin
        with observe_worker(folder, owner, 10) as observer:
            result = wait(folder, owner)
        closed = now()
        attempt.update(submit_to_closed_ns=closed - begin, observer=observer)
        rows = all_rows(folder, owner)
        attempt.update(
            query_all_ns=now() - closed,
            submit_to_result_ns=now() - begin,
            cli_cpu_ns=child_cpu() - cpu,
            disk_growth_bytes=disk(folder) - start_size,
            summary_digest=digest(result["summary"]),
            rows_digest=digest(rows),
            sources=result["summary"]["sources"],
            checks=result["summary"]["checks"],
            row_count=len(rows),
            originals=result["originals"],
            status=result["status"],
        )
        require(result["status"] == "complete", result["summary"])
        require([s["id"] for s in attempt["sources"]] == sources, "changed source selection")
        require(
            len(attempt["checks"]) == 2 and all(check["passed"] for check in attempt["checks"]),
            attempt["checks"],
        )
        require(
            sum(s["observations"] for s in attempt["sources"]) == len(rows), "row count mismatch"
        )
        if SOURCE[device] in sources:
            require(attempt["originals"], "missing GPU stream")
            attempt["device"] = [
                r for r in rows if r.get("scope") == "visible device" and r.get("selected")
            ]
            require(len(attempt["device"]) == 1, "ambiguous target device")
            summaries = [r for r in rows if r.get("name") == "gpu_pass_end"]
            require(
                len(summaries) == 1 and summaries[0]["checks"]["all_elements"] is True, summaries
            )
            require(summaries[0]["pass"] == 0 and not summaries[0].get("dropped"), summaries)
        else:
            require(not any(r["_source"] == SOURCE[device] for r in rows), "unexpected GPU source")
    work = check_work(folder, device)
    if sources is not None:
        require(result["summary"]["execution"]["pid"] == work["application_pid"], "wrong workload")
    require(
        work["application_pid" if sources is None else "parent_pid"] == observer["pid"],
        "worker snapshot unavailable or unbound",
    )
    require(
        {work["application_pid"], observer["pid"]} <= {p["pid"] for p in observer["processes"]}
        and not any(k in observer for k in ("error", "reused_pid", "truncated")),
        "missing or incomplete observer snapshots",
    )
    attempt.update(work=work, checked=True)


def modes(device):
    helper = SOURCE[device]
    return {
        "direct": None,
        "empty": [],
        "process": ["process"],
        "gpu": [helper],
        "combined": ["process", helper],
    }


def verify(root):
    os.environ["HUNIN_PERMISSIONS"] = "read"
    data = json.loads((root / "cost.json").read_text())
    require(data["hunin_sha256"] == file_digest(BIN), "changed Hunin")
    device = data["device"]
    for name, checksum in data["inputs"].items():
        path = root / name
        require(path.parent == root and not path.is_symlink(), "invalid input location")
        require(file_digest(path) == checksum, "changed workload input")
    order = list(modes(device))
    expected = [f"0-{name}" for name in order] + [f"1-{name}" for name in reversed(order)]
    for report, trial_name in zip(data["results"], expected, strict=True):
        name = report["folder"]
        require(name == trial_name and report.get("checked"), report)
        require(name == f"{report['round']}-{report['mode']}", "trial mismatch")
        folder = root / name
        require(not folder.is_symlink(), "invalid trial location")
        if report["mode"] != "direct":
            owner = report["recording"]
            item = wait(folder, owner)
            require(item["status"] == report["status"] == "complete", "status changed")
            require(item["originals"] == report["originals"], "changed original metadata")
            require(digest(item["summary"]) == report["summary_digest"], "changed summary")
            require(
                digest(all_rows(folder, owner)) == report["rows_digest"], "changed observations"
            )
        require(check_work(folder, device) == report["work"], "changed application witness")
    print(json.dumps({"checked": len(data["results"]), "device": device}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", choices=SOURCE)
    parser.add_argument(
        "--counter", action="append", help="one Metal set or repeat for one CUDA group"
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--retain", type=Path)
    mode.add_argument("--verify", type=Path)
    args = parser.parse_args()
    if args.verify:
        verify(args.verify.resolve())
        return 0
    device = args.device
    require(
        (device, platform.system()) in {("metal", "Darwin"), ("cuda", "Linux")},
        "choose --device metal on macOS or --device cuda on Linux with CUDA 12.9",
    )
    root = args.retain.resolve()
    root.mkdir(mode=0o700)
    sdk, inputs = build(root, device)
    results = []
    report = {
        "device": device,
        "sdk_version": sdk,
        "host": platform.platform(),
        "machine": platform.machine(),
        "counters": args.counter,
        "compiler": subprocess.check_output(
            ["swiftc" if device == "metal" else "nvcc", "--version"], text=True
        ).strip(),
        "hunin_sha256": file_digest(BIN),
        "inputs": {p: file_digest(root / p) for p in [*inputs, "probe"]},
        "inventory": cli(root, "discover", mode="prepared")["gpu"],
        "modes": modes(device),
        "results": results,
        "notes": [
            "Two rounds with reversed order. Uncontrolled host. Descriptive measurements only.",
            "Every mode waits 80 ms after gate or native setup, before starting the application timer.",
            "Application wall and process CPU include output checks and any in-process profiling through pass completion. Peak RSS is getrusage at output.",
            "Worker and descendant snapshots can miss short work. Worker CPU excludes children. CLI CPU and total result time include retrieval of all pages. Disk growth counts project file lengths after initialization.",
            "No device isolation, separate profiler helper, replay or independent cost attribution. No physical device traffic is inferred.",
        ],
    }
    for cycle in range(2):
        order = list(modes(device).items())
        current = []
        for mode, sources in reversed(order) if cycle else order:
            attempt = {
                "mode": mode,
                "folder": f"{cycle}-{mode}",
                "round": cycle,
                "load_avg": os.getloadavg(),
            }
            current.append(attempt)
            results.append(attempt)
            try:
                trial(root, inputs, device, args.counter, sources, attempt)
            except (
                RuntimeError,
                OSError,
                subprocess.SubprocessError,
                ValueError,
                KeyError,
            ) as error:
                attempt["error"] = str(error)
        direct = next(a for a in current if a["mode"] == "direct")
        for attempt in current:
            if attempt.get("checked") and direct.get("checked"):
                attempt["application_delta_ns"] = (
                    attempt["work"]["application_ns"] - direct["work"]["application_ns"]
                )
    (root / "cost.json").write_text(json.dumps(report, indent=2))
    print(json.dumps(report, indent=2))
    return int(any(not a.get("checked") for a in results))


if __name__ == "__main__":
    raise SystemExit(main())
