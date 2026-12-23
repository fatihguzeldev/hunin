"""Record host evidence. A successful smoke check alone never marks support verified."""

import argparse
import json
import hashlib
import shutil
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import time

from workspace import BIN
from browser_matrix import prepare_browser, exercise_browser

HOSTS = ("Linux", "Darwin", "Windows")
RUNTIMES = (
    "python",
    "pypy",
    "node",
    "deno",
    "bun",
    "chromium",
    "firefox",
    "c",
    "cpp",
    "rust",
    "csharp",
    "go",
    "java",
    "php",
    "ruby",
    "safari",
)
WEB = ("node", "deno", "bun", "chromium", "firefox", "safari")
MODES = ("launch", "attach", "prepared", "combined")


def inventory():
    for host in HOSTS:
        for runtime in RUNTIMES:
            if runtime == "safari" and host != "Darwin":
                continue
            for mode in MODES:
                languages = ("js", "ts") if runtime in WEB else ("default",)
                yield {
                    "host": host,
                    "runtime": runtime,
                    "mode": mode,
                    "variants": {lang: {"support": "unknown"} for lang in languages},
                }


def cli(root, operation, **options):
    cmd = [str(BIN), "--project", str(root / "project"), "--json", operation, "-"]
    result = subprocess.run(
        cmd, input=json.dumps(options), capture_output=True, text=True, timeout=45
    )
    if result.returncode:
        detail = json.loads(result.stdout or result.stderr.splitlines()[-1])
        raise RuntimeError(str(detail.get("summary", detail))[:1000])
    return json.loads(result.stdout)


# Keep managed and interpreted targets alive over several sample periods.
# The control transcript also checks the unchanged command outside Hunin.
def prepare(root, runtime, variant):
    guide = cli(root, "sdk", language=runtime)
    files = guide["files"]
    if runtime in WEB:
        js = files.pop("probe.mjs")
        name = "probe.mts" if variant == "ts" else "probe.mjs"
        files[name] = js.replace(
            "let checksum",
            (
                "function measured() { const end = Date.now() + 450; while (Date.now() < end) {} }\nmeasured();\nlet checksum"
                + (": number" if variant == "ts" else "")
            ),
        )
        args = guide["plan"]["argv"]
        args[-1] = name
        if runtime == "node" and variant == "ts":
            args.insert(1, "--experimental-strip-types")
    elif runtime in ("python", "pypy"):
        files["probe.py"] = files["probe.py"].replace(
            "    return sum",
            "    import time\n    open('python.ready', 'wb').close()\n    deadline=time.monotonic()+0.45\n    while time.monotonic()<deadline: pass\n    return sum",
        )
    elif runtime in ("c", "cpp"):
        name = "probe.c" if runtime == "c" else "probe.cpp"
        files[name] = (
            "#include <time.h>\nvoid measured(void){clock_t t=clock();while(clock()-t<CLOCKS_PER_SEC/2){}}\n"
            + files[name].replace("int checksum", "measured(); int checksum")
        )
    elif runtime == "rust":
        files["probe.rs"] = (
            "fn measured(){let t=std::time::Instant::now();while t.elapsed().as_millis()<450 {}}\n"
            + files["probe.rs"].replace("let checksum", "measured(); let checksum")
        )
    elif runtime == "ruby":
        files["probe.rb"] = "def measured; sleep(0.45); end\nmeasured\n" + files["probe.rb"]
    elif runtime == "php":
        files["probe.php"] = files["probe.php"].replace(
            "<?php", "<?php\nfunction measured(){usleep(450000);} measured();"
        )
    elif runtime == "java":
        files["Probe.java"] = files["Probe.java"].replace(
            "int checksum",
            "long end=System.nanoTime()+450000000; while (System.nanoTime()<end) {} int checksum",
        )
    elif runtime == "csharp":
        files["Probe.cs"] = "System.Threading.Thread.Sleep(450);\n" + files["Probe.cs"]
    if runtime in ("c", "cpp") and sys.platform == "linux":
        files["calls.c"] = cli(root, "sdk", language="linux-calls")["files"]["calls.c"]
    if runtime == "rust" and sys.platform == "linux":
        files["wall.c"] = cli(root, "sdk", language="linux-wall")["files"]["wall.c"]
    for path, data in files.items():
        (root / path).write_text(data)
    if guide["build"]:
        build = guide["build"].copy()
        if "wall.c" in files:
            subprocess.run(
                ["cc", "-O2", "-fPIC", "-c", "wall.c", "-o", "wall.o"],
                cwd=root,
                check=True,
                timeout=30,
            )
            build += [
                "-C",
                "force-frame-pointers=yes",
                "-C",
                "link-arg=wall.o",
                "-C",
                "link-arg=-lc",
            ]
        if "calls.c" in files:
            subprocess.run(
                ["cc", "-c", "calls.c", "-o", "calls.o"], cwd=root, check=True, timeout=30
            )
            build += ["-rdynamic", "-finstrument-functions", "calls.o", "-ldl"]
        if runtime == "csharp":
            build += ["--disable-build-servers", "-p:UseSharedCompilation=false"]
        subprocess.run(build, cwd=root, timeout=90, capture_output=True, check=True)
    plan = guide["plan"]
    plan.update(cwd=str(root), inputs=list(files), interval_ms=40, preparation_ms=30000)
    if runtime == "csharp":
        plan["inputs"].append("out/Probe.dll")
    if runtime == "java":
        plan["inputs"] += ["Probe.class", "Hunin.class"]
    tool = (guide["build"] or plan["argv"])[0]
    info = subprocess.run(
        [tool, "version" if runtime == "go" else "--version"],
        capture_output=True,
        text=True,
        timeout=10,
        check=True,
    )
    version = (info.stdout or info.stderr).strip().splitlines()[:3]
    metadata = dict(
        tool=shutil.which(tool),
        version=version,
        build=build if guide["build"] else None,
        sdk=guide["bundle_sha256"],
        inputs={name: hashlib.sha256(data.encode()).hexdigest() for name, data in files.items()},
    )
    if runtime in ("python", "pypy"):
        expected = "PyPy" if runtime == "pypy" else "CPython"
        actual = subprocess.check_output(
            [plan["argv"][0], "-c", "import platform; print(platform.python_implementation())"],
            text=True,
            timeout=10,
        ).strip()
        if actual != expected:
            raise RuntimeError(f"{plan['argv'][0]} selected {actual}, expected {expected}")
        metadata["implementation"] = actual
    return plan, metadata


def exercise(root, runtime, mode, base):
    plan = dict(base)
    plan["sources"] = ["process"]
    process = None
    profile = None
    if mode == "launch":
        plan["mode"] = "launch"
        plan["checks"] = {"stdout": base["checks"]["stdout"], "exit_code": 0}
    elif mode == "attach":
        if runtime in ("python", "pypy"):
            (root / "python.ready").unlink(missing_ok=True)
        process = subprocess.Popen(
            base["argv"], cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE
        )
        plan = {"pid": process.pid, "mode": "attach", "interval_ms": 20, "duration_ms": 120}
    else:
        if mode == "combined":
            plan["sources"].append("sdk")
        else:
            plan["checks"] = {"stdout": base["checks"]["stdout"], "exit_code": 0}
        profile = {
            "go": "go.cpu",
            "python": "python.wall",
            "pypy": "python.wall",
            "node": "node.cpu",
            "deno": "deno.cpu",
            "bun": "bun.cpu",
            "ruby": "ruby.calls",
            "php": "php.calls",
            "java": "hotspot.jfr",
            "csharp": "coreclr.eventpipe",
        }.get(runtime)
        if sys.platform == "linux" and runtime in ("c", "cpp"):
            profile = "linux.calls"
        if runtime == "rust" and sys.platform == "linux":
            profile = "linux.wall"
        if profile is None and sys.platform == "darwin":
            profile = "macos.sample"
        if profile is None:
            return {
                "support": "missing implementation",
                "reason": "no selected independent code source for this runtime",
            }
        plan["sources"].append(profile)
        if runtime == "deno":
            plan["argv"] = [*plan["argv"][:2], "--allow-sys=inspector", *plan["argv"][2:]]
        if profile.endswith(".calls"):
            plan["function"] = "measured"
        if runtime == "php" and os.getenv("HUNIN_XDEBUG"):
            plan["xdebug"] = os.environ["HUNIN_XDEBUG"]
        if runtime == "java" and shutil.which("jfr"):
            plan["jfr_tool"] = str(Path(shutil.which("jfr")).resolve())
        if runtime == "csharp" and os.getenv("HUNIN_TRACE_EXPORT"):
            plan["eventpipe_tool"] = os.environ["HUNIN_TRACE_EXPORT"]
    try:
        if process and runtime in ("python", "pypy"):
            # A launcher may exec the real interpreter after Popen returns.
            deadline = time.monotonic() + 5
            while not (root / "python.ready").is_file():
                if process.poll() is not None or time.monotonic() >= deadline:
                    raise ValueError("interpreter did not reach measured work before attach")
                time.sleep(0.001)
        review = cli(root, "preview", plan=plan)
        if not review["admissible"]:
            return {"support": "blocked", "sources": review["sources"]}
        handle = cli(root, "record", plan=plan, request=mode, preview=review)["id"]
        item = cli(root, "wait", id=handle, timeout_ms=30000)
        if process and process.poll() is not None:
            raise ValueError("target did not survive detach")
    finally:
        if process:
            try:
                stdout, stderr = process.communicate(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise
            if process.returncode or stdout.strip() != b"1777":
                raise ValueError("independent attach output mismatch")
    summary = item["summary"]
    check = summary["checks"]
    metrics = cli(root, "query", id=handle, source="process", limit=1000)["rows"]
    counts = {
        name: sum(row["name"] == name for row in metrics)
        for name in ("cpu_time", "resident_memory")
    }
    verified_output = process is not None or (len(check) >= 2 and all(c["passed"] for c in check))
    passed = (
        min(counts.values()) >= 2
        and verified_output
        and item["status"] == ("stopped" if process else "complete")
    )
    result = {
        "support": "unknown",
        "smoke": passed,
        "counts": counts,
        "application_output": verified_output,
        "sources": [
            {k: s[k] for k in ("id", "status", "reason", "observations")}
            for s in summary["sources"]
        ],
        "mode": plan["mode"],
        "launches": review["effects"]["launches"],
        "profile": profile,
        "program": review["binding"].get("program"),
        "options": plan.get("argv"),
        "execution": summary["execution"]["target"],
    }
    if profile:
        rows = cli(root, "query", id=handle, source=profile, limit=2)
        result["profile_rows"] = rows["result"]["included"]
        result["smoke"] &= bool(result["profile_rows"])
    if mode == "combined":
        sdk = cli(root, "query", id=handle, source="sdk")["rows"]
        result["sdk_agrees"] = any(
            e.get("name") == "checksum" and e.get("value") == 1777 for e in sdk
        )
        result["smoke"] &= result["sdk_agrees"]
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", nargs="+", choices=RUNTIMES, default=[])
    parser.add_argument("--modes", nargs="+", choices=MODES, default=MODES)
    args = parser.parse_args()
    rows = list(inventory())
    host = platform.system()
    for runtime in dict.fromkeys(args.run):
        selected = [
            r
            for r in rows
            if r["runtime"] == runtime and r["host"] == host and r["mode"] in args.modes
        ]
        if not selected:
            parser.error("no matching host")
        for variant in selected[0]["variants"]:
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                browser = runtime in ("chromium", "firefox", "safari")
                try:
                    cli(root, "init")
                    if browser:
                        base, metadata = prepare_browser(cli, root, runtime, variant)
                    else:
                        base, metadata = prepare(root, runtime, variant)
                        direct = subprocess.run(
                            base["argv"], cwd=root, capture_output=True, timeout=30, check=True
                        )
                        if direct.stdout.strip() != b"1777":
                            raise ValueError("independent control failed")
                except Exception as error:
                    for row in selected:
                        row["variants"][variant] = {"support": "blocked", "reason": str(error)}
                    print(runtime, variant, "blocked", error, file=sys.stderr)
                    continue
                for row in selected:
                    try:
                        evidence = (
                            exercise_browser(cli, root, row["mode"], base)
                            if browser
                            else exercise(root, runtime, row["mode"], base)
                        )
                    except Exception as error:
                        evidence = {"support": "failed verification", "reason": str(error)}
                    evidence["configuration"] = metadata
                    if evidence.get("smoke") is False:
                        evidence["support"] = "failed verification"
                    row["variants"][variant] = evidence
                    print(
                        runtime,
                        variant,
                        row["mode"],
                        evidence.get("smoke", evidence["support"]),
                        file=sys.stderr,
                    )
    assert len(rows) == 184 and len({(r["host"], r["runtime"]) for r in rows}) == 46
    for row in rows:
        for item in row["variants"].values():
            if item["support"] == "unknown" and "missing" not in item:
                item["missing"] = (
                    "negative controls, code attribution and provider completeness"
                    if item.get("smoke")
                    else "unexercised configuration"
                )
    print(
        json.dumps(
            {
                "binary": hashlib.sha256(BIN.read_bytes()).hexdigest() if args.run else None,
                "os": platform.platform(),
                "arch": platform.machine(),
                "host": host,
                "uid": os.getuid() if hasattr(os, "getuid") else None,
                "results": rows,
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
